/**
 * What the `canvas.projects` capability grants one tool or command call: the registered design-canvas project folders,
 * read and write (read only for a Claude Design export), and the sources their design systems link, read only. Nothing else. The grant is built by the host from
 * its own registry; the plugin never names a path, and the trees (`fs.tree`, `tree-grant.ts`) end with the call.
 *
 * - A person's or planner's call gets the projects the registry holds, or the one project its input names.
 * - An executor's call gets only the projects inside its own task's worktree: the copy of a project the task works on, or a
 *   project that lives in the worktree, and the sources inside that worktree. A project of another place is not there.
 */
import { realpathSync, statSync } from "node:fs";
import { isAbsolute, posix, relative, sep } from "node:path";
import { CoreError } from "../core/errors";
import { readIndexFile } from "../canvas/files";
import { readExportInfo } from "../canvas/export-info";
import { getProject, listProjects, listViews, type ProjectRow, type ViewRow } from "../canvas/store";
import { projectState } from "../canvas/scan";
import { readTask } from "../tasks/store";
import { getRun, stepsOfRun } from "../workflow/store";
import type { TaskRecord } from "../tasks/types";
import type { Ctx } from "../types";
import type { PluginCaller } from "./tools-protocol";
import { CALL_TREES_MAX } from "./tree-protocol";
import { withTrees, type TreeRequest } from "./tree-grant";

/** A project and its source take two trees each, so one call reaches this many projects. */
export const CANVAS_CALL_PROJECTS_MAX = CALL_TREES_MAX / 2;
const PROJECT_ID = /^cnv_[a-z2-7]{10}$/;
const denied = (message: string): never => { throw new CoreError("capability_denied", message); };

/** The tree names a project gets: `project-<id>` and `source-<id>` (ids have no `_` in a tree name). */
export const projectTreeName = (projectId: string) => `project-${projectId.replace("_", "-")}`;
export const sourceTreeName = (projectId: string) => `source-${projectId.replace("_", "-")}`;

const real = (path: string): string | null => { try { return realpathSync.native(path); } catch { return null; } };
const inside = (root: string, path: string) => path === root || path.startsWith(root.endsWith(sep) ? root : root + sep);

/**
 * The linked source of a project, as a path below `repo`: normalised, with no `..` segment left, so it cannot leave the
 * repository. No link is followed here; the grant checks that (`tree-grant.ts`). The index is the agent's text: a source
 * that is not inside the repository is no source.
 */
function sourceBelow(repo: string, root: string, named?: string): string | null {
  const read = readIndexFile(root);
  const source = named ?? (read.ok ? read.index.system?.source : undefined);
  if (!source || source.includes("\0")) return null;
  const path = isAbsolute(source) ? relative(repo, source) : source;
  if (!path || isAbsolute(path)) return null;
  const normal = posix.normalize(path.split(sep).join("/")).replace(/\/+$/, "");
  if (normal === "" || normal === "." || normal.split("/").includes("..")) return null;
  return normal;
}

/**
 * The linked source of a project as a tree request: the repository's real path and the source's real path below it. A
 * source whose real path (links followed, the disk's own spelling of its case) is not strictly inside the repository, or
 * that is missing, is no source. Null when the project links none.
 */
export function linkedSourceRequest(project: Pick<ProjectRow, "root" | "repo">): { root: string; path: string } | null {
  if (project.repo === null) return null;
  const repo = real(project.repo), root = real(project.root);
  const below = repo !== null && root !== null ? sourceBelow(repo, root) : null;
  if (repo === null || below === null) return null;
  const target = real([repo, ...below.split("/")].join(sep));
  if (target === null || target === repo || !inside(repo, target)) return null;
  return { root: repo, path: relative(repo, target).split(sep).join("/") };
}

/** The absolute folder a project's design system source lives in (normalised, real), or null when it links none inside its repository. */
export function linkedSourcePath(project: Pick<ProjectRow, "root" | "repo">): string | null {
  const request = linkedSourceRequest(project);
  return request === null ? null : [request.root, ...request.path.split("/")].join(sep);
}

/** Where the caller reaches a project: its folder, and the folder its linked source is relative to. */
interface Place { root: string; repo: string | null; readOnly?: boolean }

/** Which copy of a project a person or planner names: a build run's worktree (`run`) or a view (`view`, as `pacer canvas --view`). */
export interface ViewChoice { run?: unknown; view?: unknown }
const RUN_ID = /^run_[a-z2-7]{10}$/, VIEW_ID = /^(task|checkout):[A-Za-z0-9_-]{1,128}$/;

/** The views of a project, scanned again once when the one asked for is not known yet (a step's worktree made a moment ago). */
function viewsFinding(ctx: Ctx, projectId: string, wanted: (v: ViewRow) => boolean): ViewRow[] {
  const ok = () => listViews(ctx, projectId).filter(v => v.state === "ok" && wanted(v));
  const found = ok();
  if (found.length) return found;
  try { projectState(ctx, projectId); } catch { return []; }
  return ok();
}

/** The copy of the project a person or planner chose: the newest step worktree of a run that holds it, or a named view. */
function chosenPlace(ctx: Ctx, project: ProjectRow, choice: ViewChoice): Place {
  if (choice.view !== undefined) {
    if (typeof choice.view !== "string" || !VIEW_ID.test(choice.view)) return denied("view is task:<task id> or checkout:<id>, as pacer canvas show lists them");
    const view = viewsFinding(ctx, project.id, v => v.view === choice.view)[0];
    const root = view ? real(view.root) : null;
    if (!view || root === null) return denied(`${project.id} has no view ${choice.view}`);
    const worktree = view.taskId ? readTask(ctx, view.taskId)?.worktree : undefined;
    return { root, repo: worktree ? real(worktree) : null, readOnly: true };
  }
  if (typeof choice.run !== "string" || !RUN_ID.test(choice.run)) return denied("run is a run id such as run_abcdefghij");
  const run = getRun(ctx, choice.run);
  if (!run) return denied(`there is no run ${choice.run}`);
  const steps = stepsOfRun(ctx, run.id).filter(step => step.taskId).sort((a, b) => b.startedAt - a.startedAt);
  const order = steps.map(step => step.taskId!);
  const views = viewsFinding(ctx, project.id, v => v.taskId !== null && order.includes(v.taskId));
  const view = order.map(id => views.find(v => v.taskId === id)).find(Boolean);
  const root = view ? real(view.root) : null;
  if (!view || root === null) return denied(`run ${run.id} has no worktree with project ${project.id} yet: a step of the run must have started`);
  const worktree = readTask(ctx, view.taskId!)?.worktree;
  // Another agent's live worktree: read, never written, by a person's or planner's call.
  return { root, repo: worktree ? real(worktree) : null, readOnly: true };
}

function placeFor(ctx: Ctx, project: ProjectRow, caller: PluginCaller, task: Pick<TaskRecord, "id" | "worktree"> | undefined, choice: ViewChoice = {}): Place | null {
  const projectRoot = real(project.root), repo = project.repo === null ? null : real(project.repo);
  const chosen = choice.run !== undefined || choice.view !== undefined;
  if (caller.kind === "executor" && chosen) return denied("an executor reads the project in its own worktree; leave out run and view");
  if (caller.kind !== "executor") return chosen ? chosenPlace(ctx, project, choice) : projectRoot === null ? null : { root: projectRoot, repo };
  const worktree = task?.worktree ? real(task.worktree) : null;
  if (!worktree || task?.id !== caller.taskId) return null;
  // The task's own copy of the project, else the project itself when it lives in the worktree.
  const view = viewsFinding(ctx, project.id, v => v.taskId === caller.taskId)[0];
  const viewRoot = view ? real(view.root) : null;
  const root = viewRoot !== null && inside(worktree, viewRoot) ? viewRoot : projectRoot !== null && inside(worktree, projectRoot) ? projectRoot : null;
  return root === null ? null : { root, repo: worktree };
}

/**
 * A folder of the project's repository the call's input names to read (`from`): read only, like a linked source, and below
 * the repository (the task's worktree for an executor). A file names its folder. Anything else is refused.
 */
function namedSource(place: Place, project: ProjectRow, from: unknown): string {
  // The plugin records `from` as the source and refuses an absolute one: refuse it here, before a tree is granted for it.
  if (typeof from === "string" && (isAbsolute(from) || /^[A-Za-z]:[\\/]/.test(from))) return denied("from is a path below the repository, such as design/system, not an absolute path");
  const repo = place.repo === null ? null : real(place.repo);
  const below = typeof from === "string" && repo !== null ? sourceBelow(repo, place.root, from) : null;
  // `.` segments mean nothing; `..` is never part of a source.
  const parts = below === null ? null : below.split("/").filter(part => part !== "." && part !== "");
  const target = parts === null || repo === null || parts.includes("..") ? null : real([repo, ...parts].join(sep));
  if (parts === null || target === null || !inside(repo!, target)) return denied(`${project.id}: that source is not a folder of its repository`);
  let isFile = false;
  try { isFile = statSync(target).isFile(); } catch { return denied("that source does not exist"); }
  const folder = (isFile ? parts.slice(0, -1) : parts).join("/");
  // A file at the top of the repository would name the repository itself.
  if (folder === "") return denied("the repository root is not a source: name a folder of it");
  return folder;
}

/**
 * The trees one call of a plugin that declares `canvas.projects` gets. `projectId` is the project the call's input names, if
 * it names one: it must be registered (and, for an executor, inside its worktree), or the call is refused before the plugin
 * sees anything. Without one, the most recently opened projects the caller reaches, as many as fit in one call.
 * A source that is missing or may not be granted is left out; the project still is.
 */
export function canvasTreeRequests(ctx: Ctx, caller: PluginCaller, task: Pick<TaskRecord, "id" | "worktree"> | undefined, projectId?: unknown, notes: string[] = [], from?: unknown, choice: ViewChoice = {}): TreeRequest[] {
  let projects: ProjectRow[];
  if (from !== undefined && projectId === undefined) return denied("a source to read needs the project it belongs to");
  if ((choice.run !== undefined || choice.view !== undefined) && projectId === undefined) return denied("a run or view to read needs the project it belongs to");
  if (projectId !== undefined) {
    const project = typeof projectId === "string" && PROJECT_ID.test(projectId) ? getProject(ctx, projectId) : null;
    if (!project?.token) return denied("that project is not registered");
    projects = [project];
  } else {
    projects = listProjects(ctx).sort((a, b) => b.openedAt - a.openedAt);
  }
  const requests: TreeRequest[] = [];
  let reached = 0;
  for (const project of projects) {
    const place = placeFor(ctx, project, caller, task, choice);
    if (place === null) {
      if (projectId !== undefined) return denied(caller.kind === "executor" ? "that project is not inside this task's worktree" : "that project's folder is not available");
      continue;
    }
    if (reached >= CANVAS_CALL_PROJECTS_MAX) break;
    // A Claude Design export is read-only: its tools may read the boards, never change them.
    const own: TreeRequest[] = [{ name: projectTreeName(project.id), root: place.root, mode: place.readOnly || readExportInfo(place.root) ? "read" : "read-write" }];
    let below = place.repo === null ? null : sourceBelow(project.repo ?? place.repo, place.root);
    if (from !== undefined && projectId !== undefined) below = namedSource(place, project, from);
    if (place.repo !== null && below !== null) own.push({ name: sourceTreeName(project.id), root: place.repo, path: below, mode: "read" });
    // The source is optional: a missing or ungrantable one must not take the project with it.
    const kept: TreeRequest[] = [];
    for (const request of own) {
      try { withTrees(ctx, [request]); kept.push(request); }
      catch (error) {
        if (!(error instanceof CoreError)) throw error;
        // A project the caller named must work. Among the recent ones, a folder that cannot be granted is skipped and said.
        if (request === own[0] && projectId !== undefined) throw error;
        // A source the caller named must work too: dropping it would let the call go on as if it had none.
        if (request === own[1] && from !== undefined) throw error;
        notes.push(`${request === own[0] ? "project" : "source of project"} ${project.id} was left out of the call: ${error.message}`);
        if (request === own[0]) break;
      }
    }
    requests.push(...kept);
    if (kept.length) reached++;
  }
  return requests;
}

/** The directory trees of one call, or undefined when it has none. */
export function canvasResources(ctx: Ctx, caller: PluginCaller, task: Pick<TaskRecord, "id" | "worktree"> | undefined, projectId?: unknown, notes: string[] = [], from?: unknown, choice: ViewChoice = {}) {
  return withTrees(ctx, canvasTreeRequests(ctx, caller, task, projectId, notes, from, choice));
}
