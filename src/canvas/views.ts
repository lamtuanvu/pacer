// Views of a canvas project: the base checkout (the main checkout's copy when it exists),
// the worktree of every task in the same repository that is running or awaits review, and
// folders of the project opened from other checkouts that no task owns. A view whose folder
// is gone is reported as `missing`; discovery never throws for a missing or unreadable path.
import { lstatSync, readFileSync, realpathSync, statSync } from "node:fs";
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { listTasksWhere, taskStoreVersion } from "../tasks/store";
import type { TaskRecord } from "../tasks/types";
import type { Ctx } from "../types";
import { readExportInfo } from "./export-info";
import { runWorktreePath } from "../supervisor/worktree";
import { getRun, stepByTaskLineage, workflowSchemaPresent } from "../workflow/store";
import { addCheckout, baseEverSeen, canvasDatabase, isBuildRun, listCheckouts, listViews, removeCheckout, runsOfProject, setProjectRoot, type ProjectRow, type ViewRow } from "./store";

export const BASE_VIEW = "base";
export const taskView = (taskId: string): string => `task:${taskId}`;
/** A plain extra view: the project's folder in another checkout no task owns, named after that checkout. */
export const checkoutView = (name: string): string => `checkout:${name}`;
/** A live run's own worktree (its run branch), where the work the person accepted is merged: a plain extra view named after the run. */
export const runView = (runId: string): string => checkoutView(`run-${runId}`);
/** The run a run view shows, or null for any other view. */
export const runOfView = (view: string): string | null => /^checkout:run-(run_[a-z2-7]{10})$/.exec(view)?.[1] ?? null;
/** Every view name: `base`, `task:<task id>` or `checkout:<name>`. */
export const VIEW_PATTERN = /^(?:base|task:[A-Za-z0-9_-]{1,128}|checkout:[A-Za-z0-9_-]{1,32})$/;

/** A task's worktree counts while the task runs (or waits for an answer) or waits for the person's review. */
export function taskCountsAsView(t: TaskRecord): boolean {
  if (t.archived || t.dismissed || !t.worktree) return false;
  if (t.state === "running" || t.state === "needs_input") return true;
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
export function gitCommonDir(path: string): string | null {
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

/** The branch checked out at `path` (its own HEAD, linked worktrees included), or null when
 *  detached or not in git. Reads only `.git` and `HEAD`, like gitCommonDir. */
export function checkoutBranch(path: string): string | null {
  try {
    let dir = realpathSync(path);
    for (;;) {
      const dotGit = join(dir, ".git");
      let st;
      try { st = statSync(dotGit); } catch { st = null; }
      let gitdir: string | null = null;
      if (st?.isDirectory()) gitdir = dotGit;
      else if (st?.isFile()) {
        const m = /^gitdir:\s*(.+)$/m.exec(readFileSync(dotGit, "utf8"));
        if (!m) return null;
        gitdir = resolve(dir, m[1]!.trim());
      }
      if (gitdir) {
        const head = /^ref:\s*refs\/heads\/(.+)$/m.exec(readFileSync(join(gitdir, "HEAD"), "utf8"));
        return head ? head[1]!.trim() : null;
      }
      const parent = dirname(dir);
      if (parent === dir) return null;
      dir = parent;
    }
  } catch {
    return null;
  }
}

/** The checkout containing `dir` (the nearest folder with a `.git` entry), or null. */
export function gitToplevel(dir: string): string | null {
  for (let cur = dir; ; cur = dirname(cur)) {
    try {
      lstatSync(join(cur, ".git"));
      return cur;
    } catch { /* keep walking */ }
    if (dirname(cur) === cur) return null;
  }
}

/** The main checkout of a repository whose shared git directory is `<main>/.git`; null for a bare or separate git dir. */
export function mainCheckout(commonDir: string): string | null {
  return basename(commonDir) === ".git" ? dirname(commonDir) : null;
}

/** A checkout's short name: a linked worktree's git name, else its folder name; safe for a view name. */
export function checkoutName(top: string): string {
  let name = basename(top);
  try {
    const m = /^gitdir:\s*(.+)$/m.exec(readFileSync(join(top, ".git"), "utf8"));
    if (m) name = basename(m[1]!.trim());
  } catch { /* the main checkout or no git: the folder name */ }
  const safe = name.replace(/[^A-Za-z0-9_-]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 32);
  return safe || "checkout";
}

/** Where a project folder belongs: its identity and its base folder. `folder` is a real path. */
export interface ProjectPlace { root: string; repo: string | null; relPath: string | null; commonDir: string | null; opened: { top: string } | null }

/**
 * The identity of the project in `folder`: the repository's shared git directory and the
 * folder's path inside its checkout. The base folder is the main checkout's copy when it
 * holds a canvas.json, else `folder` itself. `opened` is set when `folder` lies in another checkout.
 */
export function projectPlace(folder: string, o: { taskCheckout?: (top: string) => boolean } = {}): ProjectPlace {
  // A Claude Design export is read as it is, in the folder that was opened: it is never moved onto another checkout's copy.
  if (readExportInfo(folder)) {
    folder = realOr(folder);
    const own = gitToplevel(folder);
    const commonDir = own ? gitCommonDir(own) : null;
    return own === null ? { root: folder, repo: null, relPath: null, commonDir: null, opened: null }
      : { root: folder, repo: own, relPath: relative(own, folder).split(sep).join("/"), commonDir, opened: null };
  }
  const top = gitToplevel(folder);
  if (top === null) return { root: folder, repo: null, relPath: null, commonDir: null, opened: null };
  const relPath = relative(top, folder).split(sep).join("/");
  const commonDir = gitCommonDir(top);
  const main = commonDir ? mainCheckout(commonDir) : null;
  const realMain = main ? realOr(main) : null;
  if (realMain && realMain !== top) {
    const copy = join(realMain, relPath);
    if (hasIndexFile(copy)) return { root: realOr(copy), repo: realMain, relPath, commonDir, opened: { top } };
    // A task's worktree is that task's view, never the base: the base is the main checkout's copy even before it exists there
    // (a run's work reaches it through review and publish), so it is not lost when the worktree is removed.
    if (isDirectory(realMain) && o.taskCheckout?.(top)) return { root: copy, repo: realMain, relPath, commonDir, opened: { top } };
  }
  return { root: folder, repo: top, relPath, commonDir, opened: null };
}

/** Where a project planned in `repo` at `folder` (relative, e.g. `design/sign-in/`) will live: its base in the main checkout. Null outside git. */
export function plannedPlace(repo: string, folder: string): Omit<ProjectPlace, "opened"> | null {
  const top = gitToplevel(realOr(repo));
  const commonDir = top ? gitCommonDir(top) : null;
  const main = commonDir ? mainCheckout(commonDir) : null;
  if (!top || !commonDir || !main) return null;
  const realMain = realOr(main);
  const relPath = relative(top, join(realOr(repo), folder)).split(sep).join("/").replace(/\/+$/, "");
  if (!relPath || relPath.startsWith("..")) return null;
  return { root: join(realMain, relPath), repo: realMain, relPath, commonDir };
}

/** Whether the checkout `top` is the worktree of a task that is running or waits for its review. */
export function taskOwnsCheckout(ctx: Ctx, top: string): boolean {
  const real = realOr(top);
  return candidateTasks(ctx).some(t => !!t.worktree && realOr(t.worktree) === real);
}

/** Whether `folder` holds a canvas.json (even a malformed one): only then is it a project folder fit to be a base. */
const hasIndexFile = (folder: string): boolean => {
  try { return statSync(join(folder, "canvas.json")).isFile(); } catch { return false; }
};

const realOr = (path: string): string => { try { return realpathSync(path); } catch { return path; } };

/** Records `folder` (in another checkout) as a plain extra view of the project. */
export function rememberCheckout(ctx: Ctx, projectId: string, folder: string, top: string): void {
  addCheckout(ctx, projectId, folder, checkoutName(top));
}

/**
 * Keeps the base view on the main checkout's copy: when the project's base is another
 * checkout's folder (the main copy did not exist when it was opened) and the main copy now
 * exists, the base moves there and the old folder stays as a plain extra view.
 */
export function settleBaseRoot(ctx: Ctx, project: ProjectRow): ProjectRow {
  if (project.relPath === null || readExportInfo(project.root)) return project;
  const common = project.commonDir ?? (project.repo ? gitCommonDir(project.repo) : null);
  const main = common ? mainCheckout(common) : null;
  if (!main) return project;
  const realMain = realOr(main);
  const copy = join(realMain, project.relPath);
  if (copy === project.root || realOr(copy) === project.root || !hasIndexFile(copy)) return project;
  const root = realOr(copy);
  if (!setProjectRoot(ctx, project.id, root, realMain)) return project;
  const oldTop = gitToplevel(project.root);
  if (oldTop && isDirectory(project.root)) addCheckout(ctx, project.id, project.root, checkoutName(oldTop));
  return { ...project, root, repo: realMain };
}

// Candidate tasks are re-read only when the task store changes.
const candidates = new Map<string, { version: string; tasks: TaskRecord[] }>();
function candidateTasks(ctx: Ctx): TaskRecord[] {
  const version = taskStoreVersion(ctx);
  const cached = candidates.get(ctx.pacerHome);
  if (cached?.version === version) return cached.tasks;
  const tasks = listTasksWhere(ctx, { states: ["running", "needs_input", "done", "partial"] }).filter(taskCountsAsView);
  candidates.set(ctx.pacerHome, { version, tasks });
  return tasks;
}

/** A base folder in the main checkout that was never there yet: a run's project before its work is published. Empty, not missing. */
export function baseNotCreated(ctx: Ctx, project: ProjectRow): boolean {
  return project.relPath !== null && !!project.repo && !isDirectory(project.root) && isDirectory(project.repo)
    && realOr(join(project.repo, project.relPath)) === project.root && !baseEverSeen(ctx, project.id);
}

export function discoverViews(ctx: Ctx, project: ProjectRow): ViewRow[] {
  const views: ViewRow[] = [{
    projectId: project.id, view: BASE_VIEW, root: project.root, taskId: null,
    state: isDirectory(project.root) || baseNotCreated(ctx, project) ? "ok" : "missing",
  }];
  if (!project.repo || project.relPath === null) return views;
  const common = project.commonDir ?? gitCommonDir(project.repo);
  if (!common) return views;
  const seen = new Set<string>();
  let known: Set<string> | null = null;
  // A view this project already knew: a stored view row or a recorded revision.
  const knownViews = (): Set<string> => {
    if (known) return known;
    known = new Set(listViews(ctx, project.id).map(v => v.view));
    for (const r of canvasDatabase(ctx).query<{ view: string }, [string]>(
      "SELECT DISTINCT view FROM canvas_revisions WHERE project_id = ?").all(project.id)) known.add(r.view);
    return known;
  };
  for (const t of candidateTasks(ctx)) {
    const worktree = t.worktree!;
    const root = join(worktree, project.relPath);
    if (root === project.root || realOr(root) === project.root || seen.has(t.id)) continue;
    // The worktree may be gone; the task's brief repository still names the repository.
    const taskCommon = gitCommonDir(worktree) ?? gitCommonDir(t.brief.repo);
    if (taskCommon !== common) continue;
    const view = taskView(t.id);
    let state: ViewRow["state"];
    if (isDirectory(root)) state = "ok";
    // A worktree without the project folder is not a view of it.
    else if (isDirectory(worktree)) continue;
    // A worktree that is gone stays visible as missing only if it was a view before.
    else if (knownViews().has(view)) state = "missing";
    else continue;
    seen.add(t.id);
    views.push({ projectId: project.id, view, root, taskId: t.id, state });
  }
  // A live run of the project merges the work the person accepts (a chosen variant, an accepted revision) into its run branch, whose
  // worktree no task owns. While the run goes on that copy is a view, so the chosen boards stay on the canvas between its steps; once the
  // person approved the design and the run ended done, its copy stays a view: the approved boards are built from there.
  for (const { runId, worktree } of runWorktrees(ctx, project)) {
    const root = join(worktree, project.relPath);
    if (gitCommonDir(worktree) !== common || !isDirectory(root)) continue;
    views.push({ projectId: project.id, view: runView(runId), root, taskId: null, state: "ok" });
  }
  // Folders opened from other checkouts that no task owns: shown while they exist.
  const taken = new Set(views.map(v => realOr(v.root)));
  for (const c of listCheckouts(ctx, project.id)) {
    if (taken.has(realOr(c.root))) continue;
    if (!isDirectory(c.root)) { removeCheckout(ctx, project.id, c.root); continue; }
    views.push({ projectId: project.id, view: checkoutView(c.name), root: c.root, taskId: null, state: "ok" });
  }
  return views.sort((a, b) => (a.view === BASE_VIEW ? -1 : b.view === BASE_VIEW ? 1 : a.view.localeCompare(b.view)));
}

/** The worktrees, on disk, of the project's live runs (canvas.kind.start or the approved review links a run to its project), and of its newest
 *  run that ended done: its approved design. */
function runWorktrees(ctx: Ctx, project: ProjectRow): { runId: string; worktree: string }[] {
  if (!workflowSchemaPresent(ctx)) return [];
  const out: { runId: string; worktree: string }[] = [];
  let doneSeen = false;
  for (const runId of runsOfProject(ctx, project.id)) {
    const run = getRun(ctx, runId);
    const live = !!run && ["running", "waiting"].includes(run.status);
    if (!run || !live && (run.status !== "done" || doneSeen)) continue;
    const runTop = gitToplevel(realOr(run.repo));
    const tops = [...new Set([project.repo, runTop].filter((t): t is string => !!t))];
    const worktree = tops.map(top => runWorktreePath(ctx, top, runId)).find(isDirectory);
    if (!worktree) continue;
    // Of the done runs, the one whose worktree is kept (the last to end: it pruned the others) is shown.
    if (!live) doneSeen = true;
    out.push({ runId, worktree });
  }
  return out;
}

/**
 * Where a view stands among the copies of one run's boards, so each board of the run is shown once: the run, and how new its copy is. A step
 * at work (running, or parked for the person's accept) holds the newest copy, newest step first; then the run's own worktree, where accepted work
 * is merged; then steps that are over (a critique that reported), whose copy may be older than the run branch. Null for a view of no run's step,
 * and for a fan-out branch's: variants before the person chose are different boards.
 */
export function runCopy(ctx: Ctx, view: Pick<ViewRow, "view" | "taskId">): { runId: string; rank: number } | null {
  const run = runOfView(view.view);
  if (run) return { runId: run, rank: 1 };
  if (!view.taskId || !workflowSchemaPresent(ctx)) return null;
  const step = stepByTaskLineage(ctx, view.taskId);
  if (!step || step.branch !== undefined) return null;
  const atWork = step.status === "running" || step.status === "waiting";
  return { runId: step.runId, rank: atWork ? 2 + step.startedAt / 1e12 : step.startedAt / 1e12 };
}

/**
 * A view of a build run's step (a run canvas.kind.build started): its worktree carries the design only as the build's input. The canvas never
 * shows it (the Build tab owns that run); it stays a view for the build's own agent and for `verify --run`, which read the step's worktree.
 */
export function buildStepView(ctx: Ctx, view: Pick<ViewRow, "taskId">): boolean {
  if (!view.taskId || !workflowSchemaPresent(ctx)) return false;
  const step = stepByTaskLineage(ctx, view.taskId);
  return !!step && isBuildRun(ctx, step.runId);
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
