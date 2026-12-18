// The design canvas's /v3 operations (phase 1): projects and boards. State lives in the
// task store (src/canvas/store.ts) and the project folder, so the native host keeps these
// TypeScript-forwarded; the protocol change is additive and v3-only (P4). Every index
// write goes through writeProjectIndex (expect_rev, one rev bump), and every mutation
// pokes the watcher, so canvas_project/canvas_board entity events come from one place.
//
// Authority (spec "Operations, events and tools"): an executor is limited to projects
// inside its own worktree (a project whose base is elsewhere is reached through its copy in
// the worktree, and the executor sees only base and its own task's view); setting status
// `approved` needs the `human` participant and is recorded in the service against the board's
// content (ADR 0033 decision 8). As caller-policy.ts notes, this is not a hard boundary
// against a same-user agent that reads the operator token.
import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { boardId, projectId, view } from "@pacer/protocol-schema/client/params/canvas";
export { boardId, projectId, view };
import { z } from "zod";
import {
  closeSync, constants, fchmodSync, fstatSync, fsyncSync, readSync, lstatSync, mkdirSync, openSync, readdirSync, realpathSync, renameSync,
  statSync, unlinkSync, writeSync,
} from "node:fs";
import { randomBytes } from "node:crypto";
import { Database } from "bun:sqlite";
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import type { OpDef, OpDeps } from "./ops";
import type { Ctx } from "../types";
import { readFileSync } from "node:fs";
import { CoreError } from "../core/errors";
import { isExecutorSession } from "../install/role";
import { callerParticipant } from "../messaging/participants";
import { readTask } from "../tasks/store";
import { publish } from "../link/publish";
import { ASSET_FILE_LIMIT, BOARD_FILE_LIMIT, readBoardFile, readIndexFile, resolveInProject } from "../canvas/files";
import { canvasIndexSchema, type BoardEntry, type CanvasIndex } from "../canvas/schema";
import { boardKey, forgetProjectState, projectState, scanProject, writeProjectIndex, type BoardState, type ProjectState } from "../canvas/scan";
import {
  bumpProject, clearApproval, closeProject, getProject, linkRunProject, listProjects, listRevisions, openProject, readBlob, recordApproval, recordRevision,
  setSendMode,
  type ProjectRow,
} from "../canvas/store";
import { BASE_VIEW, gitCommonDir, gitToplevel, mainCheckout, plannedPlace, projectPlace, rememberCheckout, taskOwnsCheckout, taskView } from "../canvas/views";
import { pokeCanvas } from "../canvas/watch";
import { forgetReports, requestReport, type ReportOptions } from "../canvas/report";
import { dropFindings, FINDINGS_BLOCK, gateBoard, gateRefusal, listFindings, announceBoardFindings, markOverridden, projectCheckers, projectKinds, runChecks } from "../canvas/check";
import { FINDING_SEVERITIES, forgetKinds, recordOverride, setChecksApply } from "../canvas/findings";
import { forgetShots, screenshotBoard } from "../canvas/screenshot";
import { storedVerify } from "../canvas/findings";
import { lastAttempt, latestShots, shotFile } from "../canvas/shots";
import { builtReport, forgetBuilt, storeBuiltReport } from "../canvas/verify";
import { VIEWPORT_WIDTHS } from "../canvas/report-schema";
import { agentThread, exportThreads } from "../canvas/comments";
import { listAttachments, publicAttachment } from "../canvas/attach";
import { reviewContext, runOfProject, type ReviewContext } from "../canvas/run-link";
import { getDefinition, getRun } from "../workflow/store";
import { appendActivity } from "../activity/log";
import { existingBuildRun, oneBuildAtATime, planBuild, BUILD_BOARDS_MAX } from "../canvas/build";
import { startRun } from "../workflow/engine";
import { engineDeps } from "./ops-workflow";
import { disableKind, enableKind, listKinds, previewKind } from "../canvas/kinds";
import { planStart, releaseFolder } from "../canvas/start";
import { startRunForCaller } from "./ops-workflow";

const COMMENTS_FILE = "comments.json";

export const op = <P extends z.ZodTypeAny>(def: OpDef<P>) => def as unknown as OpDef;


/** The platform absolute-path rule. The package schema only pre-checks the syntax (it cannot import node:path); this is the check that counts, with main's error shape (invalid_input, "<field>: must be an absolute path"). */
const requireAbsolute = <P extends z.ZodTypeAny>(schema: P, field: string): P =>
  schema.superRefine((v, c) => {
    const p = (v as Record<string, unknown>)[field];
    if (typeof p === "string" && !isAbsolute(p)) c.addIssue({ code: "custom", path: [field], message: "must be an absolute path" });
  }) as unknown as P;

const INDEX_FILE = "canvas.json";
const DEFAULT_ASSETS = "system";
/** Export refuses projects larger than this many files (assets included). */
const EXPORT_FILE_LIMIT = 10_000;
export { ASSET_FILE_LIMIT };
const COPY_CHUNK = 64 * 1024;

const within = (path: string, root: string): boolean => path === root || path.startsWith(root.endsWith(sep) ? root : root + sep);

/** Real path of `path`, or of its deepest existing ancestor joined with the missing tail. */
function realOrAncestor(path: string): string {
  const tail: string[] = [];
  let cur = resolve(path);
  for (;;) {
    try {
      const real = realpathSync(cur);
      return tail.length ? join(real, ...tail) : real;
    } catch (e) {
      const code = (e as NodeJS.ErrnoException).code;
      if (code !== "ENOENT" && code !== "ENOTDIR") throw new CoreError("invalid_input", "path cannot be resolved");
      // A dangling link is never walked past.
      try { lstatSync(cur); throw new CoreError("invalid_input", "path is a broken link"); } catch (le) { if (le instanceof CoreError) throw le; }
      const parent = dirname(cur);
      if (parent === cur) throw new CoreError("invalid_input", "path cannot be resolved");
      tail.unshift(basename(cur));
      cur = parent;
    }
  }
}

/**
 * The calling executor's worktree (real path), or null when the caller is not an
 * executor. An executor whose task or worktree is unknown is refused outright.
 */
export function executorWorktree(ctx: Ctx): string | null {
  return executorScope(ctx)?.worktree ?? null;
}

/** The calling executor's task and worktree (real path), or null when the caller is not an executor. */
function executorScope(ctx: Ctx): { taskId: string; worktree: string } | null {
  if (!ctx.env.PACER_WORK_GRANT && !isExecutorSession(ctx)) return null;
  const refuse = () => new CoreError("not_allowed", "PACER_ROLE=executor: canvas projects are limited to your own worktree, and it is unknown.");
  let taskId: string | null = null;
  try {
    const me = callerParticipant(ctx).id;
    taskId = me.startsWith("task:") ? me.slice(5) : null;
  } catch {
    throw refuse();
  }
  const worktree = taskId ? readTask(ctx, taskId)?.worktree : null;
  if (!taskId || !worktree) throw refuse();
  try {
    return { taskId, worktree: realpathSync(worktree) };
  } catch {
    throw refuse();
  }
}

const OUTSIDE_WORKTREE = "PACER_ROLE=executor: canvas projects and exports are limited to paths inside your own worktree.";

/** Refuses an executor caller acting on a path outside its worktree. Symlinks are resolved first. */
export function assertCanvasPathAllowed(ctx: Ctx, path: string): void {
  const worktree = executorWorktree(ctx);
  if (worktree === null) return;
  if (!within(realOrAncestor(path), worktree)) throw new CoreError("not_allowed", OUTSIDE_WORKTREE);
}

/** The operations an executor never runs: closing the person's project (its preview token, pictures and reports go with it), and removing or restoring a board. */
const NOT_FOR_EXECUTORS = new Set(["canvas.project.close", "canvas.board.remove", "canvas.board.restore", "canvas.kind.list", "canvas.kind.enable", "canvas.kind.disable", "canvas.kind.start", "canvas.kind.build"]);
const executorRefusal = (ctx: Ctx, name: string): void => {
  if (NOT_FOR_EXECUTORS.has(name) && (ctx.env.PACER_WORK_GRANT || isExecutorSession(ctx))) throw new CoreError("not_allowed", "PACER_ROLE=executor: closing a canvas project, removing or restoring a board, and canvas kinds are for the person and the planner.");
};

/** What only the person does, with the refusal an agent caller gets; null for anything else. */
function personOnly(name: string, params: Record<string, unknown>): string | null {
  if (name === "canvas.board.set" && params?.status === "approved") return CANVAS_APPROVE_REFUSAL;
  if (name === "canvas.board.set" && params?.override_findings === true) return CANVAS_OVERRIDE_REFUSAL;
  if (name === "canvas.project.set") return "Canvas project settings are for the person.";
  if (name === "canvas.url.report") return CANVAS_URL_REPORT_REFUSAL;
  if (name === "canvas.kind.build") return CANVAS_BUILD_REFUSAL;
  // A preview changes nothing; turning a kind on or off is the person's consent (it enables a plugin, opens its tools to planners and writes skills into their harnesses).
  if ((name === "canvas.kind.enable" && params?.preview !== true) || name === "canvas.kind.disable") return CANVAS_KIND_REFUSAL;
  if (name === "canvas.kind.start") return CANVAS_START_REFUSAL;
  if (name === "canvas.comment.add") return "Adding a comment to a board is for the person; agents reply on an existing thread.";
  if (name === "canvas.comment.send") return "Sending comments to an agent is for the person.";
  if (name === "canvas.comment.setState" && params?.state !== "addressed") return "Resolving or reopening a comment thread is for the person; agents can only mark it addressed.";
  return null;
}

export const CANVAS_KIND_REFUSAL = "Turning a canvas kind on or off is for the person, in their own terminal (pacer canvas enable <kind>): it enables a plugin, lets planner sessions use its tools and installs its skill.";
/**
 * A run's checks need its kind's plugin. When the person turned the kind off while the run goes on, the check step is told what to turn on,
 * instead of finding nothing to check and carrying on as if the boards passed. A project outside any run keeps the quiet answer.
 */
function refuseWhileKindIsOff(ctx: Ctx, project: Pick<ProjectRow, "id" | "root">): void {
  const remembered = projectKinds(ctx, project);
  if (!remembered.length) return;
  const link = runOfProject(ctx, project.id);
  const run = link ? getRun(ctx, link.runId) : null;
  if (!run || (run.status !== "running" && run.status !== "waiting")) return;
  const off = listKinds(ctx).find(k => remembered.includes(k.kind) && !k.enabled);
  if (off) throw new CoreError("not_allowed", `Turn on ${off.title} first: its checks are off, and this project belongs to a run that needs them`, `pacer canvas enable ${off.kind}`);
}

export const CANVAS_START_REFUSAL = "Starting a run from a canvas kind is for the person: the run spends their agents' time. Agents inside a run never start another this way.";
export const CANVAS_BUILD_REFUSAL = "Starting a build run from approved boards is for the person (pacer canvas build <id> <board>...): it runs a workflow on their repository.";
export const CANVAS_URL_REPORT_REFUSAL = "Loading a built screen in a browser is for the person; agents verify a screen with the design plugin's verify tool.";
export const CANVAS_APPROVE_REFUSAL = "Setting a board's status to approved is for the person; agent callers cannot approve.";
/** What to do about blocking findings, said to whoever asked: a person can override; an agent fixes them. */
function refusalHint(ctx: Ctx, deps: OpDeps, id: string, board: string, n: number, unrendered: boolean): string {
  let person = false;
  try { person = callerParticipant(ctx, deps).id === "human"; } catch { /* not a person */ }
  const fix = `Fix ${n === 1 ? "it" : "them"} (pacer canvas findings ${id} --board ${board})`;
  const render = unrendered ? " Open this project's canvas in pacer so a page can render the board, then run pacer canvas check " + id + "." : "";
  return person
    ? `${fix}, or set the status again with --override-findings (pacer canvas board set ${id} ${board} --status <status> --override-findings); the override holds for this content only.${render}`
    : `${fix}.${render} Only the person can override the findings.`;
}

export const CANVAS_OVERRIDE_REFUSAL = "Overriding a board's blocking findings is for the person; agent callers fix them instead.";

/** Caller checks shared by the operations and, before a call is forwarded on the
 *  operator token, by assertCallerCanInvoke: what only the person does, and the executor's worktree scope. */
export function assertCanvasCall(ctx: Ctx, name: string, params: Record<string, unknown>, deps: OpDeps = {}, clientSide = false): void {
  executorRefusal(ctx, name);
  const refusal = personOnly(name, params);
  if (refusal !== null) {
    let me: string;
    try { me = callerParticipant(ctx, deps).id; } catch { me = ""; }
    if (me !== "human") throw new CoreError("not_allowed", refusal);
  }
  // Operations on a thread name no project: before forwarding, it is found through the thread.
  if (clientSide && typeof params?.thread === "string") {
    const thread = peek<{ project_id: string; view: string; sent_to: string | null; held_by: string | null }>(ctx,
      "SELECT t.project_id, t.view, t.sent_to, a.task_id AS held_by FROM canvas_threads t LEFT JOIN canvas_attachments a ON a.project_id = t.project_id AND a.view = t.view WHERE t.id = ?", params.thread);
    const place = thread && peekProject(ctx, thread.project_id);
    if (thread && place && !seesThread(ctx, projectFolder(ctx, place), thread.view, thread.sent_to, v => thread.held_by === v)) throw new CoreError("not_found", `unknown comment thread ${params.thread}`);
  }
  if ((name === "canvas.project.open" || name === "canvas.project.create") && typeof params?.path === "string") assertCanvasPathAllowed(ctx, params.path);
  if (name === "canvas.project.export" && typeof params?.out === "string") assertCanvasPathAllowed(ctx, params.out);
  if (typeof params?.id === "string" && name.startsWith("canvas.") && name !== "canvas.project.list") {
    // A client never creates the canvas tables: it peeks read-only, and the service decides.
    const place = clientSide ? peekProject(ctx, params.id) : getProject(ctx, params.id);
    if (place !== null) {
      const access = projectFolder(ctx, place);
      // A board in another task's view is not the executor's to read or picture.
      if (VIEW_READS.has(name) && typeof params.view === "string" && !seesView(access, params.view)) throw new CoreError("not_found", `unknown board ${String(params.board)} in view ${params.view}`);
    }
  }
}
const VIEW_READS = new Set(["canvas.board.get", "canvas.board.report", "canvas.board.screenshot", "canvas.finding.list", "canvas.check.run"]);

type Place = Pick<ProjectRow, "root" | "repo" | "relPath" | "commonDir">;

/** One row, read without creating or migrating the store; null when unknown. */
function peek<T>(ctx: Ctx, sql: string, id: string): T | null {
  const path = join(ctx.pacerHome, "state", "tasks.db");
  let db: Database | null = null;
  try {
    db = new Database(path, { readonly: true });
    return db.query<T, [string]>(sql).get(id);
  } catch {
    return null; // No store or no canvas table yet: nothing to check before forwarding.
  } finally {
    db?.close();
  }
}

/** The stored place of a project; null when unknown. */
function peekProject(ctx: Ctx, id: string): Place | null {
  const r = peek<{ root: string; repo: string | null; rel_path: string | null; common_dir?: string | null }>(ctx, "SELECT * FROM canvas_projects WHERE id = ?", id);
  return r ? { root: r.root, repo: r.repo, relPath: r.rel_path, commonDir: r.common_dir ?? null } : null;
}

/** The project folder's real path, or null when it cannot be resolved. */
function realRootOf(root: string): string | null {
  try { return realpathSync(root); } catch { return null; }
}

/**
 * The folder the caller acts on for a project, as a real path (null when it is gone), and the
 * view it is. Anyone but an executor acts on the base folder. An executor acts on the base
 * folder when it lies inside its worktree, else on the project's copy in its worktree (same
 * repository, same relative path), which is its task's view; anything else is refused. The
 * stored root is a string; the folder or a parent may have been swapped for a link since, so
 * the check is on the real path, and callers do their file work on that same path.
 */
function projectFolder(ctx: Ctx, project: Place): { root: string | null; view: string; taskId: string | null } {
  const real = realRootOf(project.root);
  const scope = executorScope(ctx);
  if (scope === null) return { root: real, view: BASE_VIEW, taskId: null };
  if (real !== null && within(real, scope.worktree)) return { root: real, view: BASE_VIEW, taskId: scope.taskId };
  const common = project.relPath === null ? null : project.commonDir ?? (project.repo ? gitCommonDir(project.repo) : null);
  if (common && gitCommonDir(scope.worktree) === common) {
    const copy = realRootOf(join(scope.worktree, project.relPath!));
    if (copy !== null && within(copy, scope.worktree)) return { root: copy, view: taskView(scope.taskId), taskId: scope.taskId };
  }
  throw new CoreError("not_allowed", OUTSIDE_WORKTREE);
}

export interface Access { project: ProjectRow; root: string | null; view: string; taskId: string | null }

/** An open project the caller may act on, with the folder it acts on (null when the folder is gone). */
export function requireProject(ctx: Ctx, id: string): Access {
  const project = getProject(ctx, id);
  if (!project || !project.token) throw new CoreError("not_found", `unknown canvas project ${id}`);
  return { project, ...projectFolder(ctx, project) };
}

/** As requireProject, for operations that touch the project's files. */
function requireProjectFiles(ctx: Ctx, id: string): Access & { root: string } {
  const access = requireProject(ctx, id);
  if (access.root === null) throw new CoreError("not_found", "project folder not found");
  return access as Access & { root: string };
}

/**
 * What a caller may see of a project's state: everything, or for an executor only the base
 * view and its own task's view (never other tasks' worktrees).
 */
export const seesView = (access: Pick<Access, "taskId">, view: string): boolean =>
  access.taskId === null || view === BASE_VIEW || view === taskView(access.taskId);

/** Whether comments sent to this participant were sent to the calling task, or to one whose work it continues. */
export function sentToCaller(ctx: Ctx, access: Pick<Access, "taskId">, sentTo: string | null | undefined): boolean {
  const seen = new Set<string>();
  for (let id = sentTo ? access.taskId : null; id && !seen.has(id); id = readTask(ctx, id)?.retryOf ?? null) {
    if (sentTo === `task:${id}`) return true;
    seen.add(id);
  }
  return false;
}

/**
 * Whether the caller may see a thread: it is on a view the caller sees, or pacer brought it to the caller's task
 * from another view (an accepted task's, a checkout's). `held` tells whether a task holds the thread's view; an
 * executor only ever attaches itself to its own, so any other was given to it.
 */
export const seesThread = (ctx: Ctx, access: Pick<Access, "taskId">, view: string, sentTo: string | null | undefined, held: (taskId: string) => boolean): boolean =>
  seesView(access, view) || held(access.taskId!) || sentToCaller(ctx, access, sentTo);

function scoped(access: Pick<Access, "taskId">, state: ProjectState): ProjectState {
  if (access.taskId === null) return state;
  const shown = (view: string) => seesView(access, view);
  return { ...state, views: state.views.filter(v => shown(v.view)), boards: state.boards.filter(b => shown(b.view)) };
}

/** Opens (or reopens) the project whose folder is `folder` (a real path). Another checkout's copy, opened by a person, becomes a plain extra view. */
function openRoot(ctx: Ctx, folder: string, chosen?: string): ProjectRow {
  // Opened from a task's worktree (by the task itself or by the person): that worktree is the task's view, and the base stays the main checkout's copy.
  const place = projectPlace(folder, { taskCheckout: top => executorScope(ctx) !== null || taskOwnsCheckout(ctx, top) });
  const index = chosen === undefined ? readIndexFile(folder) : null;
  const name = chosen ?? (index?.ok ? index.index.name : basename(folder));
  const project = openProject(ctx, { root: place.root, repo: place.repo, relPath: place.relPath, name, commonDir: place.commonDir });
  if (project.root !== folder && executorScope(ctx) === null) {
    const top = gitToplevel(folder);
    if (top) rememberCheckout(ctx, project.id, folder, top);
  }
  return project;
}

async function settled(ctx: Ctx, access: Pick<Access, "taskId">, id: string): Promise<ProjectState> {
  await pokeCanvas(ctx, id);
  return scoped(access, projectState(ctx, id));
}

/** The board a caller means: in the view it names, else base, or for an executor its own changed copy when it has one. */
function boardFor(ctx: Ctx, p: { id: string; board: string; view?: string }): { project: ProjectRow; board: BoardState } {
  const access = requireProject(ctx, p.id);
  const state = scoped(access, projectState(ctx, p.id));
  const find = (v: string) => state.boards.find(b => b.id === p.board && b.view === v);
  const wanted = p.view ?? BASE_VIEW;
  const board = p.view === undefined && find(access.view) || find(wanted);
  if (!board) throw new CoreError("not_found", `unknown board ${p.board} in view ${wanted}`);
  return { project: state.project, board };
}

type RenderParams = z.infer<(typeof OP_SCHEMAS)["canvas.board.report"]["params"]>;

/** What a caller wants rendered, with the board's own size and light unless it says otherwise. */
function renderArgs(ctx: Ctx, p: RenderParams): [Ctx, string, string, ReportOptions] {
  const { board } = boardFor(ctx, p);
  const size = (n: number, max: number) => Math.min(max, Math.max(1, Math.round(n)));
  const viewport = p.viewport ?? { w: size(board.viewport ? VIEWPORT_WIDTHS[board.viewport] : board.w, 4096), h: size(board.h, 8192) };
  return [ctx, p.id, board.id, { view: board.view, viewport, theme: p.theme ?? "light" }];
}

const previewBase = (project: ProjectRow): string => `/canvas-preview/${project.token}/`;
const previewUrl = (project: ProjectRow, board: BoardState): string =>
  `${previewBase(project)}${encodeURIComponent(board.view)}/${board.file.split(/[/\\]/).map(encodeURIComponent).join("/")}`;

/** Current state with a fresh rev, checked against the caller's expect_rev; the index of the folder the caller acts on. */
function currentIndex(ctx: Ctx, project: ProjectRow, root: string, rev: number): CanvasIndex {
  const state = projectState(ctx, project.id);
  if (state.project.rev !== rev) {
    throw new CoreError("conflict", `canvas project ${project.id} is at revision ${state.project.rev}, not ${rev}`);
  }
  const index = readIndexFile(root);
  if (!index.ok) throw new CoreError("invalid_input", `canvas.json cannot be changed until it is fixed: ${index.error}`);
  return index.index;
}

function validIndex(index: CanvasIndex): CanvasIndex {
  const parsed = canvasIndexSchema.safeParse(index);
  if (!parsed.success) {
    const issue = parsed.error.issues[0];
    throw new CoreError("invalid_input", `${issue?.path.join(".") ?? ""}: ${issue?.message ?? "invalid canvas index"}`);
  }
  return parsed.data;
}

function findEntry(index: CanvasIndex, board: string): BoardEntry {
  const entry = index.boards.find(b => b.id === board);
  if (!entry) throw new CoreError("not_found", `unknown board ${board}`);
  return entry;
}

/** Replaces `dest` (already jail-checked) with `bytes` atomically, keeping an existing file's mode. */
function writeAtomic(dest: string, bytes: Uint8Array): void {
  let mode = 0o644;
  try {
    const st = lstatSync(dest);
    if (!st.isFile()) throw new CoreError("invalid_input", "board file must be a regular file inside the project");
    mode = st.mode & 0o777;
  } catch (e) {
    if (e instanceof CoreError) throw e;
  }
  const tmp = join(dirname(dest), `.${basename(dest)}.${randomBytes(6).toString("hex")}.tmp`);
  let fd: number;
  try {
    fd = openSync(tmp, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL, 0o600);
  } catch (e) {
    const code = (e as NodeJS.ErrnoException).code;
    if (code === "ENOENT" || code === "ENOTDIR") throw new CoreError("not_found", "the board's folder no longer exists");
    throw e;
  }
  try {
    let off = 0;
    while (off < bytes.length) off += writeSync(fd, bytes, off, bytes.length - off);
    fchmodSync(fd, mode);
    fsyncSync(fd);
    closeSync(fd);
    renameSync(tmp, dest);
  } catch (e) {
    try { closeSync(fd); } catch { /* already closed */ }
    try { unlinkSync(tmp); } catch { /* */ }
    throw e;
  }
}

/** Every regular file under the assets folder, as project-relative paths. Symlinks are skipped, never followed. */
function assetFiles(root: string, assets: string): string[] {
  let dir: string;
  try { dir = resolveInProject(root, assets); } catch { return []; }
  const out: string[] = [];
  const walk = (abs: string, rel: string) => {
    let entries;
    try {
      if (!lstatSync(abs).isDirectory()) return;
      entries = readdirSync(abs, { withFileTypes: true });
    } catch { return; }
    for (const e of entries) {
      const childRel = `${rel}/${e.name}`;
      if (e.isDirectory()) walk(join(abs, e.name), childRel);
      else if (e.isFile()) out.push(childRel);
      if (out.length > EXPORT_FILE_LIMIT) throw new CoreError("too_large", `export is limited to ${EXPORT_FILE_LIMIT} files`);
    }
  };
  walk(dir, assets.replace(/\\/g, "/").replace(/\/+$/, ""));
  return out;
}

/** Opens an asset inside the project for reading: no links, a regular file with one link, at most ASSET_FILE_LIMIT bytes. */
function openAsset(root: string, rel: string): { fd: number; size: number } {
  let fd: number;
  try {
    fd = openSync(resolveInProject(root, rel), constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  } catch (e) {
    if (e instanceof CoreError) throw e;
    const code = (e as NodeJS.ErrnoException).code;
    if (code === "ENOENT") throw new CoreError("not_found", `${rel} not found`);
    throw new CoreError("invalid_input", `${rel} must be a regular file inside the project`);
  }
  try {
    const st = fstatSync(fd);
    if (!st.isFile()) throw new CoreError("invalid_input", `${rel} must be a regular file inside the project`);
    if (st.nlink > 1) throw new CoreError("invalid_input", `${rel} has multiple hard links and may point outside the project`);
    if (st.size > ASSET_FILE_LIMIT) throw new CoreError("too_large", `${rel} is larger than ${ASSET_FILE_LIMIT} bytes`);
    return { fd, size: st.size };
  } catch (e) {
    closeSync(fd);
    throw e;
  }
}

const moved = (path: string) => new CoreError("conflict", `export target changed while writing: ${path}`);

/**
 * Creates `out/<rel>` and its folders exclusively, never following links. `out` is the export
 * folder's real path: before each file it must still resolve to itself, and each folder made
 * under it must resolve to where it was made, so a folder swapped for a link is refused.
 */
function createOut(out: string, rel: string, mode = 0o644): number {
  if (realRootOf(out) !== out) throw moved(out);
  const parts = rel.split("/");
  let dir = out;
  for (const part of parts.slice(0, -1)) {
    dir = join(dir, part);
    try {
      mkdirSync(dir, { mode: 0o755 });
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code !== "EEXIST" || !lstatSync(dir).isDirectory()) throw moved(dir);
    }
    if (realRootOf(dir) !== dir) throw moved(dir);
  }
  return openSync(join(dir, parts.at(-1)!), constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | constants.O_NOFOLLOW, mode);
}

const writeAll = (fd: number, bytes: Uint8Array): void => {
  let off = 0;
  while (off < bytes.length) off += writeSync(fd, bytes, off, bytes.length - off);
};

/** Copies one index or board file through the jail (board cap) into `out`. */
function copyBoard(root: string, rel: string, out: string): void {
  const read = readBoardFile(root, rel);
  if ("tooLarge" in read) throw new CoreError("too_large", `${rel} is larger than ${BOARD_FILE_LIMIT} bytes`);
  const fd = createOut(out, rel);
  try { writeAll(fd, read.bytes); } finally { closeSync(fd); }
}

/** Streams one asset through the jail (asset cap) into `out`; never more bytes than the cap. */
function copyAsset(root: string, rel: string, out: string): void {
  const src = openAsset(root, rel);
  try {
    const fd = createOut(out, rel);
    try {
      const buf = Buffer.allocUnsafe(COPY_CHUNK);
      let total = 0;
      for (;;) {
        const n = readSync(src.fd, buf, 0, COPY_CHUNK, null);
        if (n === 0) break;
        total += n;
        if (total > ASSET_FILE_LIMIT) throw new CoreError("too_large", `${rel} is larger than ${ASSET_FILE_LIMIT} bytes`);
        writeAll(fd, buf.subarray(0, n));
      }
    } finally {
      closeSync(fd);
    }
  } finally {
    closeSync(src.fd);
  }
}

function exportProject(ctx: Ctx, access: Pick<Access, "taskId">, projectId: string, root: string, outPath: string, person: boolean): { out: string; files: number } {
  const index = readIndexFile(root);
  if (!index.ok) throw new CoreError("invalid_input", `canvas.json cannot be exported until it is fixed: ${index.error}`);
  // comments.json is written by the export itself, last; a file of that name in the project would collide with it.
  if (lstatSync(join(root, COMMENTS_FILE), { throwIfNoEntry: false })) {
    throw new CoreError("conflict", `the project folder already has a ${COMMENTS_FILE}; the export would overwrite it with the comment threads`);
  }
  const wanted = realOrAncestor(outPath);
  if (within(wanted, root)) throw new CoreError("invalid_input", "the export folder must be outside the project folder");
  try {
    const st = lstatSync(wanted);
    if (!st.isDirectory()) throw new CoreError("conflict", "the export target exists and is not a folder");
    if (readdirSync(wanted).length) throw new CoreError("conflict", "the export folder must be empty or not exist");
  } catch (e) {
    if (e instanceof CoreError) throw e;
    mkdirSync(wanted, { recursive: true, mode: 0o755 });
  }
  // Check again on the folder as it now exists: it must be where it was checked, still
  // allowed for the caller, still outside the project and still empty. Files are then
  // written under this real path only (createOut re-checks it before each file).
  const out = realRootOf(wanted);
  if (out === null || out !== wanted) throw moved(wanted);
  assertCanvasPathAllowed(ctx, out);
  if (within(out, root)) throw new CoreError("invalid_input", "the export folder must be outside the project folder");
  if (readdirSync(out).length) throw new CoreError("conflict", "the export folder must be empty or not exist");
  const boards = new Set<string>([INDEX_FILE]);
  for (const b of index.index.boards) boards.add(b.file.replace(/\\/g, "/"));
  const assets = assetFiles(root, index.index.assets ?? DEFAULT_ASSETS).filter(f => !boards.has(f));
  if (boards.size + assets.length > EXPORT_FILE_LIMIT) throw new CoreError("too_large", `export is limited to ${EXPORT_FILE_LIMIT} files`);
  let written = 0;
  for (const [rel, asset] of [...[...boards].map(f => [f, false] as const), ...assets.map(f => [f, true] as const)]) {
    try {
      if (asset) copyAsset(root, rel, out); else copyBoard(root, rel, out);
      written++;
    } catch (e) {
      // A board listed in the index whose file is missing is skipped; anything else fails the export.
      if (e instanceof CoreError && e.code === "not_found") continue;
      throw e;
    }
  }
  const all = exportThreads(ctx, projectId);
  const doc = { ...all, threads: all.threads.filter(t => seesView(access, t.anchor.view)).flatMap(t => person ? t : agentThread(t) ?? []) };
  const fd = createOut(out, COMMENTS_FILE, 0o600);
  try { writeAll(fd, new TextEncoder().encode(`${JSON.stringify(doc, null, 2)}\n`)); } finally { closeSync(fd); }
  return { out, files: written + 1 };
}

const summary = (ctx: Ctx, project: ProjectRow) => {
  const state = projectState(ctx, project.id);
  return {
    id: state.project.id, name: state.project.name, root: state.project.root, rev: state.project.rev,
    boards: state.boards.filter(b => !b.incoming).length, index_error: state.project.indexError,
  };
};

/**
 * One entry per project identity. Rows opened before the identity was recorded (one row per
 * checkout) collapse into one: the row whose folder is the main checkout's copy, else the oldest.
 */
function oncePerIdentity(rows: ProjectRow[]): ProjectRow[] {
  const chosen = new Map<string, ProjectRow>();
  for (const p of rows) {
    const common = p.relPath === null ? null : p.commonDir ?? (p.repo ? gitCommonDir(p.repo) : null);
    const key = common ? `${common}\0${p.relPath}` : `\0${p.root}`;
    const main = common ? mainCheckout(common) : null;
    const isMain = main !== null && realRootOf(p.root) === realRootOf(join(main, p.relPath!));
    if (!chosen.has(key) || isMain) chosen.set(key, p);
  }
  const keep = new Set(chosen.values());
  return rows.filter(p => keep.has(p));
}

const NO_INDEX = "this folder has no canvas.json. To make it a canvas project, run: pacer canvas create <path> --name <name>";


/** A comparison picture's PNG as base64, for a client that shows it from memory (the desktop page cannot load the service's address); null when missing or too large. */
/** The most picture bytes one canvas.board.get answers with (before base64): one picture, or both while they fit together. */
const PICTURES_MAX_BYTES = 8 * 1024 * 1024;
type Shots = NonNullable<ReturnType<typeof latestShots>>;
type PictureRole = "built" | "board";

/**
 * The comparison's pictures as base64, within one response's budget. `true` asks for both: the built screen's first, then the
 * board's while the two fit together; one left out is named in `next`, for a call that asks for it by name. A name asks for that
 * one only. A picture that is missing, or over the budget on its own, is null.
 */
function pictureBytes(ctx: Ctx, projectId: string, shots: Shots, asked: true | PictureRole): { built: string | null; board: string | null; next?: PictureRole[] } {
  const out: { built: string | null; board: string | null; next?: PictureRole[] } = { built: null, board: null };
  let left = PICTURES_MAX_BYTES;
  for (const role of asked === true ? (["built", "board"] as const) : [asked]) {
    const file = shots[role] ? shotFile(ctx, projectId, shots[role]!) : null;
    let size: number;
    try { size = file ? statSync(file).size : -1; } catch { size = -1; }
    if (size < 0 || size > PICTURES_MAX_BYTES) continue;
    if (size > left) { (out.next ??= []).push(role); continue; }
    try { out[role] = readFileSync(file!).toString("base64"); left -= size; } catch { /* gone since: none */ }
  }
  return out;
}

/** What canvas.board.get says of the board's latest comparison: the result, whether the board changed since, and the run's pictures. */
function comparedOf(ctx: Ctx, projectId: string, board: { id: string; view: string; hash: string | null }, pictures: boolean | PictureRole | undefined) {
  const result = storedVerify(ctx, projectId, board.view, board.id);
  if (!result) return {};
  // The pictures are the ones of the run that made this result; a result recorded without them (or after a later run) shows none.
  const latest = latestShots(ctx, projectId, board.view, board.id);
  const shots = latest && latest.at === result.at ? latest : null;
  const bytes = pictures && shots ? { pictures: pictureBytes(ctx, projectId, shots, pictures) } : {};
  return { compared: { result, stale: result.hash !== board.hash, shots, ...bytes } };
}

export const canvasOps: Record<string, OpDef> = {
  "canvas.project.list": op({ ...OP_SCHEMAS["canvas.project.list"],
    handler: (ctx) => {
      const scope = executorScope(ctx);
      const projects = oncePerIdentity(listProjects(ctx)).filter(p => {
        if (scope === null) return true;
        try { projectFolder(ctx, p); return true; } catch { return false; }
      });
      return { projects: projects.map(p => summary(ctx, p)) };
    },
  }),
  "canvas.project.open": op({ ...OP_SCHEMAS["canvas.project.open"], params: requireAbsolute(OP_SCHEMAS["canvas.project.open"].params, "path"),
    handler: async (ctx, p) => {
      assertCanvasPathAllowed(ctx, p.path);
      let root: string;
      try { root = realpathSync(p.path); } catch { throw new CoreError("not_found", "project folder not found"); }
      // The path may have been swapped for a link since the first check: check the real path too.
      assertCanvasPathAllowed(ctx, root);
      if (!statSync(root).isDirectory()) throw new CoreError("invalid_input", "project path must be a folder");
      const index = readIndexFile(root);
      if (!index.ok && index.error === "missing") throw new CoreError("not_found", NO_INDEX);
      const project = openRoot(ctx, root);
      // From the first scan on, a board that no check has looked at is not shown ready (findings.ts).
      setChecksApply(ctx, project.id, projectCheckers(ctx, project.id).length > 0);
      return settled(ctx, requireProject(ctx, project.id), project.id);
    },
  }),
  "canvas.project.create": op({ ...OP_SCHEMAS["canvas.project.create"], params: requireAbsolute(OP_SCHEMAS["canvas.project.create"].params, "path"),
    handler: async (ctx, p) => {
      assertCanvasPathAllowed(ctx, p.path);
      const target = realOrAncestor(p.path);
      mkdirSync(target, { recursive: true, mode: 0o700 });
      const root = realpathSync(target);
      if (!statSync(root).isDirectory()) throw new CoreError("invalid_input", "project path must be a folder");
      assertCanvasPathAllowed(ctx, root);
      let exists = true;
      try { lstatSync(join(root, INDEX_FILE)); } catch { exists = false; }
      if (exists) throw new CoreError("conflict", "this folder already has a canvas.json; open it instead");
      const project = openRoot(ctx, root, p.name);
      // The opened row's rev: a concurrent create of the same folder gets conflict.
      writeProjectIndex(ctx, project.id, project.rev, { v: 1, name: p.name, boards: [] }, root, { base: project.root === root });
      return settled(ctx, requireProject(ctx, project.id), project.id);
    },
  }),
  "canvas.project.get": op({ ...OP_SCHEMAS["canvas.project.get"],
    handler: (ctx, p, deps) => {
      const access = requireProject(ctx, p.id);
      const state = scoped(access, projectState(ctx, p.id));
      const attachments = listAttachments(ctx, p.id).filter(a => seesView(access, a.view)).map(a => publicAttachment(a, ctx.now));
      // The kinds whose check plugins answer for this project: a screen shows findings only for a project one of them covers.
      // The run this project belongs to and what its review needs: for the person, who decides on it. An agent reads run state through the run operations.
      let run: ({ runId: string; step: string; status: string } & ReviewContext) | null = null;
      try {
        const link = callerParticipant(ctx, deps).id === "human" ? runOfProject(ctx, p.id) : null;
        run = link ? { ...link, status: getRun(ctx, link.runId)?.status ?? "unknown", ...reviewContext(ctx, p.id) } : null;
      } catch (error) { console.warn(`pacer: canvas ${p.id}: the run of this project could not be read: ${error instanceof Error ? error.message : String(error)}`); }
      return { ...state, attachments, preview_base: previewBase(state.project), check_kinds: projectKinds(ctx, state.project), run };
    },
  }),
  "canvas.project.set": op({ ...OP_SCHEMAS["canvas.project.set"],
    handler: async (ctx, p, deps) => {
      assertCanvasCall(ctx, "canvas.project.set", p, deps);
      const access = requireProject(ctx, p.id);
      if (p.send_mode !== undefined) setSendMode(ctx, p.id, p.send_mode);
      if (p.forget_check_kinds === true) { forgetKinds(ctx, p.id); projectKinds(ctx, access.project); }
      return settled(ctx, access, p.id);
    },
  }),
  "canvas.project.close": op({ ...OP_SCHEMAS["canvas.project.close"],
    handler: async (ctx, p) => {
      executorRefusal(ctx, "canvas.project.close");
      requireProject(ctx, p.id);
      let boards: BoardState[] = [];
      try { boards = scanProject(ctx, p.id, { commit: false }).state.boards; } catch { /* a gone folder: no boards to report */ }
      closeProject(ctx, p.id);
      forgetProjectState(ctx, p.id);
      forgetShots(ctx, p.id);
      forgetBuilt(ctx, p.id);
      forgetReports(ctx, p.id);
      await dropFindings(ctx, p.id);
      // A project removal implies its boards' removal; both are said, for subscribers that track boards.
      await publish(ctx, [
        ...boards.map(b => ({ type: "entity" as const, data: { kind: "canvas_board" as const, id: `${p.id}/${boardKey(b)}`, removed: true as const } })),
        { type: "entity", data: { kind: "canvas_project", id: p.id, removed: true } },
      ]);
      return { closed: true };
    },
  }),
  "canvas.project.export": op({ ...OP_SCHEMAS["canvas.project.export"], params: requireAbsolute(OP_SCHEMAS["canvas.project.export"].params, "out"),
    handler: (ctx, p, deps) => {
      const access = requireProjectFiles(ctx, p.id);
      assertCanvasPathAllowed(ctx, p.out);
      return exportProject(ctx, access, p.id, access.root, p.out, callerParticipant(ctx, deps).id === "human");
    },
  }),
  "canvas.board.list": op({ ...OP_SCHEMAS["canvas.board.list"],
    handler: (ctx, p) => {
      const access = requireProject(ctx, p.id);
      return { boards: scoped(access, projectState(ctx, p.id)).boards };
    },
  }),
  "canvas.board.get": op({ ...OP_SCHEMAS["canvas.board.get"],
    handler: (ctx, p) => {
      const { project, board } = boardFor(ctx, p);
      const attempt = lastAttempt(ctx, project.id, board.view, board.id);
      return { ...board, preview_url: previewUrl(project, board), ...comparedOf(ctx, project.id, board, p.pictures), ...(attempt ? { attempt } : {}) };
    },
  }),
  "canvas.board.report": op({ ...OP_SCHEMAS["canvas.board.report"],
    handler: async (ctx, p) => {
      const { path, report } = await requestReport(...renderArgs(ctx, p));
      return { path, truncated: report.truncated, elements: report.elements.length };
    },
  }),
  "canvas.board.screenshot": op({ ...OP_SCHEMAS["canvas.board.screenshot"],
    handler: (ctx, p) => screenshotBoard(...renderArgs(ctx, p)),
  }),
  "canvas.url.report": op({ ...OP_SCHEMAS["canvas.url.report"],
    handler: async (ctx, p, deps) => {
      assertCanvasCall(ctx, "canvas.url.report", p, deps);
      if (!deps.inService) throw new CoreError("not_allowed", "This operation requires a running service", "Start pacer serve, or open the pacer app.");
      requireProject(ctx, p.id);
      const [, , boardId, { viewport, theme }] = renderArgs(ctx, { id: p.id, board: p.board, viewport: p.viewport, theme: p.theme });
      const built = await builtReport(ctx, p.id, boardId, { url: p.url, viewport, theme });
      const path = storeBuiltReport(ctx, p.id, built.report);
      return { path, truncated: built.report.truncated, elements: built.report.elements.length, screenshot: built.screenshot, board_screenshot: built.boardScreenshot, board_screenshot_why: built.boardScreenshotWhy };
    },
  }),
  "canvas.board.set": op({ ...OP_SCHEMAS["canvas.board.set"],
    handler: async (ctx, p, deps) => {
      const access = requireProjectFiles(ctx, p.id);
      const { project, root } = access;
      assertCanvasCall(ctx, "canvas.board.set", p, deps);
      const gated = p.status === "ready" || p.status === "approved";
      if (p.override_findings !== undefined && !gated) throw new CoreError("invalid_input", "override_findings applies when the status is set to ready or approved");
      const index = currentIndex(ctx, project, root, p.expect_rev);
      const entry = { ...findEntry(index, p.board) };
      // The content the person approves, and the content the findings are checked against, read before the index is written.
      let contentHash: string | null = null;
      if (gated) {
        let read: ReturnType<typeof readBoardFile> | null = null;
        try { read = readBoardFile(root, entry.file); } catch { if (p.status === "approved") throw new CoreError("invalid_input", `${entry.file} cannot be read, so it cannot be approved`); }
        if (read && "tooLarge" in read && p.status === "approved") throw new CoreError("too_large", `${entry.file} is larger than ${BOARD_FILE_LIMIT} bytes and cannot be approved`);
        if (read && "hash" in read) contentHash = read.hash;
      }
      // Nothing to wait for unless a check plugin applies to this project.
      const gate = contentHash === null ? null : await gateBoard(ctx, p.id, p.board, access.view, contentHash, { run: deps.inService === true });
      if (gate && gate.blocks.length && !gate.overridden && p.override_findings !== true) {
        throw new CoreError("conflict", gateRefusal(p.board, p.status, gate.blocks), refusalHint(ctx, deps, p.id, p.board, gate.blocks.length, gate.unrendered), { reason: FINDINGS_BLOCK });
      }
      if (p.title !== undefined) entry.title = p.title;
      if (p.x !== undefined) entry.x = p.x;
      if (p.y !== undefined) entry.y = p.y;
      if (p.w !== undefined) entry.w = p.w;
      if (p.h !== undefined) entry.h = p.h;
      if (p.status !== undefined) entry.status = p.status;
      if (p.section !== undefined) { if (p.section === null) delete entry.section; else entry.section = p.section; }
      if (p.viewport !== undefined) { if (p.viewport === null) delete entry.viewport; else entry.viewport = p.viewport; }
      if (p.variant_of !== undefined) { if (p.variant_of === null) delete entry.variantOf; else entry.variantOf = p.variant_of; }
      const next = validIndex({ ...index, boards: index.boards.map(b => (b.id === p.board ? entry : b)) });
      writeProjectIndex(ctx, p.id, p.expect_rev, next, root, { base: access.view === BASE_VIEW });
      if (gate && gate.blocks.length && p.override_findings === true && gate.key !== null) { recordOverride(ctx, p.id, access.view, p.board, gate.key); await announceBoardFindings(ctx, p.id, access.view, p.board); }
      if (access.view === BASE_VIEW) {
        if (p.status === "approved" && contentHash !== null) recordApproval(ctx, p.id, p.board, contentHash);
        else if (p.status !== undefined) clearApproval(ctx, p.id, p.board);
      }
      return settled(ctx, access, p.id);
    },
  }),
  "canvas.board.remove": op({ ...OP_SCHEMAS["canvas.board.remove"],
    handler: async (ctx, p) => {
      executorRefusal(ctx, "canvas.board.remove");
      const access = requireProjectFiles(ctx, p.id);
      const { project, root } = access;
      const index = currentIndex(ctx, project, root, p.expect_rev);
      findEntry(index, p.board);
      const boards = index.boards.filter(b => b.id !== p.board).map(b => {
        if (b.variantOf !== p.board) return b;
        const { variantOf: _gone, ...rest } = b;
        return rest;
      });
      writeProjectIndex(ctx, p.id, p.expect_rev, validIndex({ ...index, boards }), root, { base: access.view === BASE_VIEW });
      if (access.view === BASE_VIEW) { clearApproval(ctx, p.id, p.board); forgetShots(ctx, p.id, p.board); forgetBuilt(ctx, p.id, p.board); forgetReports(ctx, p.id, p.board); }
      return settled(ctx, access, p.id);
    },
  }),
  "canvas.finding.list": op({ ...OP_SCHEMAS["canvas.finding.list"],
    handler: (ctx, p) => {
      const access = requireProject(ctx, p.id);
      if (p.view !== undefined && !seesView(access, p.view)) throw new CoreError("not_found", `unknown view ${p.view}`);
      return { findings: markOverridden(ctx, p.id, listFindings(ctx, p.id, { board: p.board, view: p.view, severity: p.severity }).filter(f => seesView(access, f.view))) };
    },
  }),
  "canvas.check.run": op({ ...OP_SCHEMAS["canvas.check.run"],
    handler: async (ctx, p, deps) => {
      const access = requireProject(ctx, p.id);
      if (p.view !== undefined && !seesView(access, p.view)) throw new CoreError("not_found", `unknown view ${p.view}`);
      // Checks need the plugin host and the pages of the service: an executor in its own process never starts them.
      if (!deps.inService && (ctx.env.PACER_WORK_GRANT || isExecutorSession(ctx))) throw new CoreError("not_allowed", "PACER_ROLE=executor: running the design checks is for the pacer service; ask the person or the planner to run them, and read the findings with canvas findings.");
      const targets = p.board === undefined
        ? scoped(access, projectState(ctx, p.id)).boards.filter(b => b.hash !== null && (p.view === undefined || b.view === p.view))
        : [boardFor(ctx, { id: p.id, board: p.board, view: p.view }).board];
      const checkers = projectCheckers(ctx, p.id).map(c => c.id);
      if (!checkers.length) refuseWhileKindIsOff(ctx, access.project);
      if (checkers.length) {
        // A few at a time: each waits for a page and for the plugins.
        for (let i = 0; i < targets.length; i += 3) await Promise.all(targets.slice(i, i + 3).map(b => runChecks(ctx, p.id, b.id, b.view)));
      } else {
        await dropFindings(ctx, p.id, undefined, undefined, { keepOverrides: true });
      }
      const shown = new Set(targets.map(b => `${b.view}/${b.id}`));
      return { checked: checkers.length ? targets.length : 0, checkers, findings: markOverridden(ctx, p.id, listFindings(ctx, p.id).filter(f => shown.has(`${f.view}/${f.board}`))) };
    },
  }),
  "canvas.kind.list": op({ ...OP_SCHEMAS["canvas.kind.list"],
    handler: ctx => { executorRefusal(ctx, "canvas.kind.list"); return { kinds: listKinds(ctx) }; },
  }),
  "canvas.kind.enable": op({ ...OP_SCHEMAS["canvas.kind.enable"],
    handler: async (ctx, p, deps) => {
      assertCanvasCall(ctx, "canvas.kind.enable", p, deps);
      if (p.preview === true) return previewKind(ctx, p.kind);
      return { applied: true as const, ...await enableKind(ctx, p.kind) };
    },
  }),
  "canvas.kind.disable": op({ ...OP_SCHEMAS["canvas.kind.disable"],
    handler: async (ctx, p, deps) => {
      assertCanvasCall(ctx, "canvas.kind.disable", p, deps);
      return { applied: true as const, ...await disableKind(ctx, p.kind) };
    },
  }),
  "canvas.kind.start": op({ ...OP_SCHEMAS["canvas.kind.start"],
    handler: async (ctx, p, deps) => {
      assertCanvasCall(ctx, "canvas.kind.start", p, deps);
      const plan = planStart(ctx, p);
      // The kind may have been turned on in another process (`pacer canvas enable` in a terminal), whose sync of the
      // plugin's workflows ended with it: the service syncs them before it starts the run.
      if (!getDefinition(ctx, plan.workflow)) {
        const { syncPluginWorkflows } = await import("../workflow/plugin-sync");
        try { await syncPluginWorkflows(ctx, plan.kind.plugin); }
        catch (error) { releaseFolder(plan.repo, plan.folder); throw error; }
      }
      let run;
      try { run = await startRunForCaller(ctx, { workflow: plan.workflow, repo: plan.repo, brief: plan.brief, ...(p.title ? { title: p.title } : {}) }, deps); }
      finally { releaseFolder(plan.repo, plan.folder); }
      // The run's project is registered at once: its base is the main checkout's copy of the folder (created when the run's work is
      // published), every step's worktree is a task view of it, and the canvas knows the run from the first step on.
      // The run is started: failing the call now would only invite a second one. A project that cannot be registered is said
      // in the activity log; the person opens the folder once the run's work is published.
      try {
        const place = plannedPlace(plan.repo, plan.folder);
        if (place) {
          const project = openProject(ctx, { ...place, name: p.title ?? plan.folder.replace(/\/$/, "").split("/").at(-1)! });
          linkRunProject(ctx, project.id, run.id);
        }
      } catch (error) {
        try {
          // "config", as other "done, but a registry or setting was not updated" warnings: the run did start; its project registry entry did not.
          appendActivity(ctx, { kind: "config", level: "warn", repo: plan.repo,
            text: `run ${run.id} started, but its canvas project ${plan.folder} could not be registered (${(error instanceof Error ? error.message : String(error)).slice(0, 200)}); open the folder with pacer canvas open once the run has written it` });
        } catch { /* the activity log must not fail a started run */ }
      }
      return { run_id: run.id, run, kind: plan.kind.kind, workflow: plan.workflow, variants: plan.variants, project_path: plan.folder };
    },
  }),
  "canvas.kind.build": op({ ...OP_SCHEMAS["canvas.kind.build"],
    handler: async (ctx, p, deps) => {
      assertCanvasCall(ctx, "canvas.kind.build", p, deps);
      if (!deps.inService) throw new CoreError("not_allowed", "This operation requires a running service", "Start pacer serve, or open the pacer app.");
      const access = requireProjectFiles(ctx, p.id);
      // One at a time per project, so a double submit finds the first one's run instead of starting a second.
      return await oneBuildAtATime(p.id, async () => {
        const plan = await planBuild(ctx, { ...access.project, root: access.root }, { boards: p.boards, ...(p.workflow !== undefined ? { workflow: p.workflow } : {}) });
        const first = existingBuildRun(ctx, plan);
        if (first) return { run: first, workflow: plan.workflow, boards: plan.boards, handoff: plan.handoff };
        const { deps: engine, spawn } = engineDeps(deps);
        const seed = { message: `design: hand off ${plan.boards.join(", ")} for the build run`, files: plan.files, base: plan.base };
        const run = await startRun(ctx, { workflow: plan.workflow, repo: plan.repo, brief: plan.brief, title: plan.title, origin: "human", seed }, spawn, engine);
        return { run, workflow: plan.workflow, boards: plan.boards, handoff: plan.handoff };
      });
    },
  }),
  "canvas.board.revisions": op({ ...OP_SCHEMAS["canvas.board.revisions"],
    handler: (ctx, p) => {
      const access = requireProject(ctx, p.id);
      const state = scoped(access, projectState(ctx, p.id));
      const board = state.boards.find(b => b.id === p.board && (p.view === undefined ? b.view === BASE_VIEW : b.view === p.view))
        ?? (p.view === undefined ? state.boards.find(b => b.id === p.board) : undefined);
      if (!board) throw new CoreError("not_found", `unknown board ${p.board}`);
      const revisions = listRevisions(ctx, p.id, board.file, p.view);
      const shown = new Set(state.views.map(v => v.view));
      return { revisions: revisions.filter(r => shown.has(r.view)) };
    },
  }),
  "canvas.board.restore": op({ ...OP_SCHEMAS["canvas.board.restore"],
    handler: async (ctx, p) => {
      executorRefusal(ctx, "canvas.board.restore");
      const access = requireProjectFiles(ctx, p.id);
      const { project, root } = access;
      const index = currentIndex(ctx, project, root, p.expect_rev);
      const entry = findEntry(index, p.board);
      // Base-view revisions only (ruling R15), or the executor's own view's: a task's content
      // reaches base by review and merge.
      const known = (v: string) => listRevisions(ctx, p.id, entry.file, v).some(r => r.hash === p.hash);
      if (!known(BASE_VIEW) && !(access.view !== BASE_VIEW && known(access.view))) {
        throw new CoreError("not_found", `no base revision ${p.hash} of ${entry.file}`);
      }
      // Verified against its hash: a torn or missing blob never reaches the board file.
      const bytes = readBlob(ctx, p.hash);
      if (!bytes) throw new CoreError("not_found", `revision ${p.hash} content is missing or damaged`);
      const dest = resolveInProject(root, entry.file);
      bumpProject(ctx, p.id, p.expect_rev);
      writeAtomic(dest, bytes);
      recordRevision(ctx, { projectId: p.id, view: access.view, file: entry.file, hash: p.hash, author: "restore", at: Date.now() }, bytes);
      return settled(ctx, access, p.id);
    },
  }),
};
