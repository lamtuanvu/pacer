// Views of a canvas project: the base checkout plus the worktree of every task in
// the same repository that is running or awaits review. A view whose folder is gone
// is reported as `missing`; discovery never throws for a missing or unreadable path.
import { readFileSync, realpathSync, statSync } from "node:fs";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { listTasksWhere, taskStoreVersion } from "../tasks/store";
import type { TaskRecord } from "../tasks/types";
import type { Ctx } from "../types";
import type { ProjectRow, ViewRow } from "./store";

export const BASE_VIEW = "base";
export const taskView = (taskId: string): string => `task:${taskId}`;

/** A task's worktree counts while the task runs or waits for the person's review. */
export function taskCountsAsView(t: TaskRecord): boolean {
  if (t.archived || t.dismissed || !t.worktree) return false;
  if (t.state === "running") return true;
  return (t.state === "done" || t.state === "partial") && !t.review && !t.resolved && !t.retriedBy;
}

/** The executor that wrote a task's files, as the task store records it. */
export function taskExecutorName(t: TaskRecord): string {
  return t.result?.executor ?? t.executor ?? t.attempts.at(-1)?.executor ?? t.requestedExecutor ?? "task";
}

export function isDirectory(path: string): boolean {
  try {
    return statSync(path).isDirectory();
  } catch {
    return false;
  }
}

/** The repository's shared git directory for any checkout path, or null. Reads only
 *  the `.git` file or folder and `commondir`, so it stays synchronous and cheap. */
function gitCommonDir(path: string): string | null {
  try {
    let dir = realpathSync(path);
    for (;;) {
      const dotGit = join(dir, ".git");
      let st;
      try { st = statSync(dotGit); } catch { st = null; }
      if (st?.isDirectory()) return realpathSync(dotGit);
      if (st?.isFile()) {
        const m = /^gitdir:\s*(.+)$/m.exec(readFileSync(dotGit, "utf8"));
        if (!m) return null;
        const gitdir = resolve(dir, m[1]!.trim());
        let common = gitdir;
        try {
          const rel = readFileSync(join(gitdir, "commondir"), "utf8").trim();
          common = isAbsolute(rel) ? rel : resolve(gitdir, rel);
        } catch { /* not a linked worktree: gitdir is the common dir */ }
        return realpathSync(common);
      }
      const parent = dirname(dir);
      if (parent === dir) return null;
      dir = parent;
    }
  } catch {
    return null;
  }
}

// Candidate tasks are re-read only when the task store changes.
const candidates = new Map<string, { version: string; tasks: TaskRecord[] }>();
function candidateTasks(ctx: Ctx): TaskRecord[] {
  const version = taskStoreVersion(ctx);
  const cached = candidates.get(ctx.pacerHome);
  if (cached?.version === version) return cached.tasks;
  const tasks = listTasksWhere(ctx, { states: ["running", "done", "partial"] }).filter(taskCountsAsView);
  candidates.set(ctx.pacerHome, { version, tasks });
  return tasks;
}

export function discoverViews(ctx: Ctx, project: ProjectRow): ViewRow[] {
  const views: ViewRow[] = [{
    projectId: project.id, view: BASE_VIEW, root: project.root, taskId: null,
    state: isDirectory(project.root) ? "ok" : "missing",
  }];
  if (!project.repo || project.relPath === null) return views;
  const common = gitCommonDir(project.repo);
  if (!common) return views;
  const seen = new Set<string>();
  for (const t of candidateTasks(ctx)) {
    const worktree = t.worktree!;
    const root = join(worktree, project.relPath);
    if (root === project.root || seen.has(t.id)) continue;
    // The worktree may be gone; the task's brief repository still names the repository.
    const taskCommon = gitCommonDir(worktree) ?? gitCommonDir(t.brief.repo);
    if (taskCommon !== common) continue;
    seen.add(t.id);
    views.push({ projectId: project.id, view: taskView(t.id), root, taskId: t.id, state: isDirectory(root) ? "ok" : "missing" });
  }
  return views.sort((a, b) => (a.view === BASE_VIEW ? -1 : b.view === BASE_VIEW ? 1 : a.view.localeCompare(b.view)));
}

/** Executor names by task id, for the task views of one discovery. */
export function viewAuthors(ctx: Ctx, views: ViewRow[]): Map<string, string> {
  const out = new Map<string, string>();
  const byId = new Map(candidateTasks(ctx).map(t => [t.id, t]));
  for (const v of views) {
    if (!v.taskId) continue;
    const t = byId.get(v.taskId);
    out.set(v.view, t ? taskExecutorName(t) : "task");
  }
  return out;
}
