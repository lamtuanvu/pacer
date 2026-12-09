import { existsSync, lstatSync, readdirSync, rmSync } from "node:fs";
import { join, relative } from "node:path";
import { agentChecksPending } from "../session/agents-checks";
import { agentWorkspaceBusy } from "../session/agents-state";
import { reviewHolds } from "../workflow/review";
import { loadStrategy } from "../config/strategy";
import { DEFAULT_RUN_LOG_DAYS, DEFAULT_RUN_LOG_MAX, validateExecution } from "../config/execution";
import { cachedPath, repoFs, withTimeout } from "../core/path-probe";
import { withLock } from "../core/lock";
import { removeTaskWorktree } from "../supervisor/worktree";
import { autoCleanEnabled, hasDisposableRuns, keptForMessages, verifiedTaskWorktreeRoot } from "./cleanup";
import { cleanTaskRuns, persistTaskDiff } from "./diff";
import { listTasksWhere, readTask, taskSettledAt } from "./store";
import { taskActivity } from "./activity";
import type { TaskRecord, TaskState } from "./types";
import type { Ctx } from "../types";

/**
 * Disk release when a task settles, before any review: build output, then the worktree itself when nothing in it is
 * uncommitted, and, on the hourly sweep, old run logs.
 *
 * A settled task's worktree used to keep its Rust `target/` and `node_modules` until a verdict, and an unreviewed task
 * kept them forever. Both are rebuildable and git-ignored, so they go as soon as the task reaches a final state. A
 * clean worktree goes too: its commits stay on the `pacer/<task-id>` branch, the review diff is saved first, and a
 * retry restores the checkout from that branch.
 */

/** States after which the task's executor no longer uses its worktree. `needs_input` is excluded: its answer resumes there. */
export const FINAL_STATES: readonly TaskState[] = ["done", "partial", "failed", "limit", "stopped"];
const ACTIVE_STATES: TaskState[] = ["queued", "running", "needs_input"];
const DAY_S = 86_400;
/** Build output is looked for this many directory levels below the worktree root (for example desktop/src-tauri/target). */
const MAX_DEPTH = 4;

/** True for a cargo target directory: cargo writes CACHEDIR.TAG and .rustc_info.json at its root. */
function cargoTarget(dir: string): boolean {
  return existsSync(join(dir, "CACHEDIR.TAG")) || existsSync(join(dir, ".rustc_info.json"));
}

/** Directories named `target` (cargo output) or `node_modules` under `root`, never following symlinks or entering .git. */
export function findBuildOutput(root: string): string[] {
  const found: string[] = [];
  const walk = (dir: string, depth: number) => {
    let entries;
    try { entries = readdirSync(dir, { withFileTypes: true }); } catch { return; }
    for (const e of entries) {
      if (!e.isDirectory() || e.name === ".git") continue;
      const path = join(dir, e.name);
      if (e.name === "node_modules" || (e.name === "target" && cargoTarget(path))) { found.push(path); continue; }
      if (depth < MAX_DEPTH) walk(path, depth + 1);
    }
  };
  walk(root, 1);
  return found;
}

/**
 * Deletes build output in a worktree. Only directories git ignores and that hold no tracked file are deleted.
 * Returns the deleted paths, relative to the worktree, and any failure.
 */
export async function releaseBuildOutput(ctx: Ctx, worktree: string): Promise<{ removed: string[]; error?: string }> {
  const found = findBuildOutput(worktree).map(p => relative(worktree, p));
  if (!found.length) return { removed: [] };
  // -z and literal pathspecs keep unusual folder names intact.
  const ignored = await ctx.run(["git", "-C", worktree, "check-ignore", "-z", "--stdin"], 30_000,
    { stdin: found.map(p => `${p}\0`).join("") });
  // check-ignore exits 1 when nothing is ignored.
  if (ignored.code !== 0 && ignored.code !== 1) return { removed: [], error: `git check-ignore failed: ${ignored.stderr.trim() || `exit ${ignored.code}`}` };
  const ignoredSet = new Set(ignored.stdout.split("\0").filter(Boolean));
  const candidates = found.filter(p => ignoredSet.has(p));
  if (!candidates.length) return { removed: [] };
  const tracked = await ctx.run(["git", "--literal-pathspecs", "-C", worktree, "ls-files", "-z", "--", ...candidates], 30_000);
  if (tracked.code !== 0) return { removed: [], error: `git ls-files failed: ${tracked.stderr.trim() || `exit ${tracked.code}`}` };
  const trackedFiles = tracked.stdout.split("\0").filter(Boolean);
  const removed: string[] = [];
  for (const rel of candidates) {
    if (trackedFiles.some(f => f === rel || f.startsWith(rel + "/"))) continue;
    const path = join(worktree, rel);
    try {
      if (lstatSync(path).isSymbolicLink()) continue;
      rmSync(path, { recursive: true, force: true });
      removed.push(rel);
    } catch (e) { return { removed, error: `could not delete ${rel}: ${e instanceof Error ? e.message : String(e)}` }; }
  }
  return { removed };
}

/**
 * Files git status would show, including untracked and ignored ones whatever the user's status settings; null when
 * git fails. `git worktree remove` deletes ignored files, so anything left after build output is deleted keeps the
 * worktree (an ignored .env or notes file is work too).
 */
async function leftoverFiles(ctx: Ctx, worktree: string): Promise<string[] | null> {
  const r = await ctx.run(["git", "-C", worktree, "status", "--porcelain", "-z", "--untracked-files=all", "--ignored=matching"], 30_000);
  return r.code === 0 ? r.stdout.split("\0").filter(Boolean) : null;
}

export type SettleResult = { buildOutput: string[]; worktreeRemoved: boolean; branch?: string; kept?: string };

/**
 * Tasks whose recorded paths hold a worktree: queued, running and waiting tasks, and settled tasks still waiting for
 * a verdict (a child task delegated from inside the worktree, for example). Read once per sweep.
 */
export function pathHolders(ctx: Ctx): TaskRecord[] {
  return listTasksWhere(ctx).filter(t => ACTIVE_STATES.includes(t.state) || !(t.review || t.dismissed || t.resolved));
}

/** Another holder uses this path. Retries of `t` are not counted: settling `t` covers the checkout they reused. */
function usedByOtherTask(t: TaskRecord, path: string, holders: TaskRecord[]): boolean {
  const byId = new Map(holders.map(h => [h.id, h]));
  const retries = (other: TaskRecord) => {
    if (ACTIVE_STATES.includes(other.state)) return false;
    for (let id = other.retryOf, n = 0; id && n < 50; n++) {
      if (id === t.id) return true;
      id = byId.get(id)?.retryOf;
    }
    return false;
  };
  const b = cachedPath(path).real;
  return holders.some(other => other.id !== t.id && !retries(other)
    && [other.worktree, other.result?.worktree, other.run?.workdir, other.brief.repo].some(p => {
      if (!p) return false;
      const a = cachedPath(p).real;
      return a === b || a.startsWith(b + "/") || b.startsWith(a + "/");
    }));
}

/**
 * The local pacer worktree a settled task ran in, or undefined. A run record names it; an attempt that ended on a
 * limit or an unresponsive executor clears the run, and then the task's recorded worktree does. Either path is only
 * used after verifiedTaskWorktreeRoot confirms it is this task's own folder under <pacerHome>/worktrees.
 */
export function settledWorktree(t: TaskRecord): string | undefined {
  if (t.run) return t.run.mode === "new" && !t.run.host ? t.run.workdir : undefined;
  // A remote run reports "<host>:<path>"; its checkout is the host's to clean.
  if (t.result?.worktree && !t.result.worktree.startsWith("/")) return undefined;
  return t.worktree?.startsWith("/") ? t.worktree : undefined;
}

/** Releases one settled task's disk under its clean lock and the agent-session lock (as cleanup takes them). */
export async function settleTask(ctx: Ctx, id: string, holders?: TaskRecord[]): Promise<SettleResult | null> {
  return withLock(ctx, `clean-${id}`, () => withLock(ctx, "agent-sessions", () => settleTaskLocked(ctx, id, holders), { staleMs: 600_000 }));
}

async function settleTaskLocked(ctx: Ctx, id: string, holders = pathHolders(ctx)): Promise<SettleResult | null> {
  const t = readTask(ctx, id);
  const wt = t && FINAL_STATES.includes(t.state) ? settledWorktree(t) : undefined;
  if (!t || !wt) return null;
  if (t.retriedBy && ACTIVE_STATES.includes(readTask(ctx, t.retriedBy)?.state ?? "done")) return null;
  const own = verifiedTaskWorktreeRoot(ctx, t, wt);
  if ("invalid" in own || !own.exists) return null;
  const root = own.path;
  if (agentChecksPending(ctx, t.id) || agentWorkspaceBusy(ctx, root) || usedByOtherTask(t, root, holders)) return null;
  const release = await releaseBuildOutput(ctx, root);
  const result: SettleResult = { buildOutput: release.removed, worktreeRemoved: false };
  if (release.error) return { ...result, kept: release.error };
  const held = reviewHolds(ctx, t.id) ? "a review is in progress" : keptForMessages(ctx, t);
  if (held) return { ...result, kept: held };
  const top = await withTimeout(() => repoFs.realpath(t.brief.repo)).catch(() => null);
  if (!top) return { ...result, kept: "source repository is missing" };
  const left = await leftoverFiles(ctx, root);
  if (left === null) return { ...result, kept: "git status failed" };
  if (left.length) return { ...result, kept: UNCOMMITTED };
  // Commits on a detached HEAD belong to no branch and would be lost with the checkout.
  const head = await ctx.run(["git", "-C", root, "symbolic-ref", "--quiet", "--short", "HEAD"], 10_000);
  if (head.code !== 0) return { ...result, kept: "HEAD is detached" };
  // The review diff must outlive the checkout; without it the worktree stays.
  try { await persistTaskDiff(ctx, t); }
  catch (e) { return { ...result, kept: `could not save the review diff: ${e instanceof Error ? e.message : String(e)}` }; }
  const removed = await removeTaskWorktree(ctx, top, root);
  if ("error" in removed) return { ...result, kept: removed.error };
  return { ...result, worktreeRemoved: true, branch: head.stdout.trim() };
}

const UNCOMMITTED = "uncommitted, untracked or ignored files";

function describe(r: SettleResult, reportKept: boolean): string | null {
  const parts: string[] = [];
  if (r.buildOutput.length) parts.push(`deleted build output (${r.buildOutput.join(", ")})`);
  if (r.worktreeRemoved) parts.push(`removed the clean worktree; branch ${r.branch} keeps its commits`);
  else if (r.kept && (reportKept || parts.length)) parts.push(`kept the worktree: ${r.kept}`);
  return parts.length ? `Settled: ${parts.join("; ")}` : null;
}

/**
 * Called when a task reaches a final state, and by the sweep. Settles the task and the retry ancestors whose checkout
 * it reused. Disabled together with `execution.auto_clean`. Records what it did in task activity.
 */
export async function autoSettleTask(ctx: Ctx, id: string, o: { holders?: TaskRecord[]; reportKept?: boolean } = {}): Promise<void> {
  try { if (!autoCleanEnabled(ctx)) return; } catch { return; }
  const seen = new Set<string>();
  for (let t = readTask(ctx, id); t && !seen.has(t.id); t = t.retryOf ? readTask(ctx, t.retryOf) : null) {
    seen.add(t.id);
    try {
      const r = await settleTask(ctx, t.id, o.holders);
      // The runner reports why a worktree stays once; the hourly sweep only reports what it deleted.
      const line = r && describe(r, o.reportKept ?? true);
      if (line) taskActivity(ctx, readTask(ctx, t.id) ?? t, "verdict", line);
    } catch (error) {
      try { taskActivity(ctx, t, "verdict", `Settle cleanup failed: ${String(error)}`); } catch { /* retried by the sweep */ }
    }
  }
}

/** Settles every final local task that still has a worktree. */
export async function settleSweep(ctx: Ctx): Promise<void> {
  let before: string | undefined, holders: TaskRecord[] | undefined;
  for (;;) {
    const page = listTasksWhere(ctx, { states: FINAL_STATES, before, limit: 100 });
    if (!page.length) return;
    for (const t of page) {
      before = t.id;
      const wt = settledWorktree(t);
      if (!wt || !existsSync(wt)) continue;
      holders ??= pathHolders(ctx);
      await autoSettleTask(ctx, t.id, { holders, reportKept: false });
    }
  }
}

export function runLogLimits(ctx: Ctx): { days: number; max: number } {
  try {
    const ex = validateExecution(loadStrategy(ctx).execution);
    return { days: ex.runLogDays ?? DEFAULT_RUN_LOG_DAYS, max: ex.runLogMax ?? DEFAULT_RUN_LOG_MAX };
  } catch { return { days: DEFAULT_RUN_LOG_DAYS, max: DEFAULT_RUN_LOG_MAX }; }
}

/**
 * Prunes run logs under <pacerHome>/runs of settled tasks: those settled more than `days` ago, and all but the `max`
 * most recently settled. Each attempt's saved review diff (diff.json) stays. Queued, running and waiting tasks, tasks
 * under review and folders that are not a task's keep everything.
 */
export function pruneRunLogs(ctx: Ctx, limits = runLogLimits(ctx)): string[] {
  const root = join(ctx.pacerHome, "runs");
  let names: string[];
  try { names = readdirSync(root, { withFileTypes: true }).filter(e => e.isDirectory() && !e.name.startsWith(".")).map(e => e.name); }
  catch { return []; }
  const settled: { id: string; at: number; task: TaskRecord }[] = [];
  for (const id of names) {
    // Other folders live here too (assistant turns, planner resumes); only a task's own folder is pruned.
    const task = readTask(ctx, id);
    if (task && FINAL_STATES.includes(task.state)) settled.push({ id, at: taskSettledAt(task), task });
  }
  settled.sort((a, b) => b.at - a.at);
  const pruned: string[] = [];
  settled.forEach((entry, index) => {
    const old = limits.days > 0 && entry.at < ctx.now - limits.days * DAY_S;
    const over = limits.max > 0 && index >= limits.max;
    if (!old && !over) return;
    if (reviewHolds(ctx, entry.id) || !hasDisposableRuns(ctx, entry.task)) return;
    try { cleanTaskRuns(ctx, entry.task); pruned.push(entry.id); } catch { /* retried on the next sweep */ }
  });
  return pruned;
}
