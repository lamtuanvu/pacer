// The design canvas's /v3 operations (phase 1): projects and boards. State lives in the
// task store (src/canvas/store.ts) and the project folder, so the native host keeps these
// TypeScript-forwarded; the protocol change is additive and v3-only (P4). Every index
// write goes through writeProjectIndex (expect_rev, one rev bump), and every mutation
// pokes the watcher, so canvas_project/canvas_board entity events come from one place.
//
// Authority (spec "Operations, events and tools"): an executor is limited to projects
// inside its own worktree; setting status `approved` needs the `human` participant. As
// caller-policy.ts notes, this is not a hard boundary against a same-user agent that
// reads the operator token.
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
import { CoreError } from "../core/errors";
import { isExecutorSession } from "../install/role";
import { callerParticipant } from "../messaging/participants";
import { readTask } from "../tasks/store";
import { publish } from "../link/publish";
import { BOARD_FILE_LIMIT, readBoardFile, readIndexFile, resolveInProject } from "../canvas/files";
import { BOARD_STATUSES, canvasIndexSchema, type BoardEntry, type CanvasIndex } from "../canvas/schema";
import { forgetProjectState, projectState, writeProjectIndex, type BoardState, type ProjectState } from "../canvas/scan";
import {
  bumpProject, closeProject, getProject, listProjects, listRevisions, openProject, readBlob, recordRevision,
  type ProjectRow,
} from "../canvas/store";
import { BASE_VIEW } from "../canvas/views";
import { pokeCanvas } from "../canvas/watch";

const op = <P extends z.ZodTypeAny>(def: OpDef<P>) => def as unknown as OpDef;

const projectId = z.string().regex(/^cnv_[a-z2-7]{10}$/);
const boardId = z.string().regex(/^[a-z0-9][a-z0-9-]{0,63}$/);
const view = z.string().regex(/^(?:base|task:[A-Za-z0-9_-]{1,128})$/);
const absPath = z.string().min(1).max(4096).refine(p => isAbsolute(p) && !p.includes("\0"), "must be an absolute path");
const expectRev = z.number().int().nonnegative();
const hash = z.string().regex(/^[0-9a-f]{64}$/);

const INDEX_FILE = "canvas.json";
const DEFAULT_ASSETS = "system";
/** Export refuses projects larger than this many files (assets included). */
const EXPORT_FILE_LIMIT = 10_000;
/** Shared assets (fonts, images) may be larger than boards (ruling R16). */
export const ASSET_FILE_LIMIT = 64 * 1024 * 1024;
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
  if (!worktree) throw refuse();
  try {
    return realpathSync(worktree);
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

export const CANVAS_APPROVE_REFUSAL = "Setting a board's status to approved is for the person; agent callers cannot approve.";

/** Caller checks shared by the operations and, before a call is forwarded on the
 *  operator token, by assertCallerCanInvoke: approval and the executor's worktree scope. */
export function assertCanvasCall(ctx: Ctx, name: string, params: Record<string, unknown>, deps: OpDeps = {}, clientSide = false): void {
  if (name === "canvas.board.set" && params?.status === "approved") {
    let me: string;
    try { me = callerParticipant(ctx, deps).id; } catch { me = ""; }
    if (me !== "human") throw new CoreError("not_allowed", CANVAS_APPROVE_REFUSAL);
  }
  if ((name === "canvas.project.open" || name === "canvas.project.create") && typeof params?.path === "string") assertCanvasPathAllowed(ctx, params.path);
  if (name === "canvas.project.export" && typeof params?.out === "string") assertCanvasPathAllowed(ctx, params.out);
  if (typeof params?.id === "string" && name.startsWith("canvas.") && name !== "canvas.project.list") {
    // A client never creates the canvas tables: it peeks read-only, and the service decides.
    const root = clientSide ? peekProjectRoot(ctx, params.id) : getProject(ctx, params.id)?.root ?? null;
    if (root !== null) assertRootAllowed(ctx, root);
  }
}

/** The stored root of a project, read without creating or migrating the store; null when unknown. */
function peekProjectRoot(ctx: Ctx, id: string): string | null {
  const path = join(ctx.pacerHome, "state", "tasks.db");
  let db: Database | null = null;
  try {
    db = new Database(path, { readonly: true });
    return db.query<{ root: string }, [string]>("SELECT root FROM canvas_projects WHERE id = ?").get(id)?.root ?? null;
  } catch {
    return null; // No store or no canvas table yet: nothing to check before forwarding.
  } finally {
    db?.close();
  }
}

/** The project folder's real path, or null when it cannot be resolved. */
function realRootOf(root: string): string | null {
  try { return realpathSync(root); } catch { return null; }
}

/**
 * Refuses an executor whose project folder does not resolve inside its worktree. The
 * stored root is a string; the folder or a parent may have been swapped for a link since,
 * so the check is on the real path, and callers do their file work on that same path.
 */
function assertRootAllowed(ctx: Ctx, root: string): string | null {
  const real = realRootOf(root);
  const worktree = executorWorktree(ctx);
  if (worktree !== null && (real === null || !within(real, worktree))) throw new CoreError("not_allowed", OUTSIDE_WORKTREE);
  return real;
}

/** An open project the caller may act on, with its folder's real path (null when the folder is gone). */
function requireProject(ctx: Ctx, id: string): { project: ProjectRow; realRoot: string | null } {
  const project = getProject(ctx, id);
  if (!project || !project.token) throw new CoreError("not_found", `unknown canvas project ${id}`);
  return { project, realRoot: assertRootAllowed(ctx, project.root) };
}

/** As requireProject, for operations that touch the project's files. */
function requireProjectFiles(ctx: Ctx, id: string): { project: ProjectRow; root: string } {
  const { project, realRoot } = requireProject(ctx, id);
  if (realRoot === null) throw new CoreError("not_found", "project folder not found");
  return { project, root: realRoot };
}

/** The repository toplevel containing `dir` (the nearest folder with a `.git` entry), or null. */
function gitToplevel(dir: string): string | null {
  for (let cur = dir; ; cur = dirname(cur)) {
    try {
      lstatSync(join(cur, ".git"));
      return cur;
    } catch { /* keep walking */ }
    if (dirname(cur) === cur) return null;
  }
}

function openRoot(ctx: Ctx, root: string, chosen?: string): ProjectRow {
  const top = gitToplevel(root);
  const index = chosen === undefined ? readIndexFile(root) : null;
  const name = chosen ?? (index?.ok ? index.index.name : basename(root));
  return openProject(ctx, { root, repo: top, relPath: top === null ? null : relative(top, root).split(sep).join("/"), name });
}

async function settled(ctx: Ctx, id: string): Promise<ProjectState> {
  await pokeCanvas(ctx, id);
  return projectState(ctx, id);
}

const previewBase = (project: ProjectRow): string => `/canvas-preview/${project.token}/`;
const previewUrl = (project: ProjectRow, board: BoardState): string =>
  `${previewBase(project)}${encodeURIComponent(board.view)}/${board.file.split(/[/\\]/).map(encodeURIComponent).join("/")}`;

/** Current state with a fresh rev, checked against the caller's expect_rev. */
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

/** Creates `out/<rel>` and its folders exclusively, never following links. */
function createOut(out: string, rel: string): number {
  const parts = rel.split("/");
  let dir = out;
  for (const part of parts.slice(0, -1)) {
    dir = join(dir, part);
    try {
      mkdirSync(dir, { mode: 0o755 });
    } catch (e) {
      if ((e as NodeJS.ErrnoException).code !== "EEXIST" || !lstatSync(dir).isDirectory()) throw new CoreError("conflict", `export target changed while writing: ${dir}`);
    }
  }
  return openSync(join(dir, parts.at(-1)!), constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL | constants.O_NOFOLLOW, 0o644);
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

function exportProject(root: string, outPath: string): { out: string; files: number } {
  const index = readIndexFile(root);
  if (!index.ok) throw new CoreError("invalid_input", `canvas.json cannot be exported until it is fixed: ${index.error}`);
  const out = realOrAncestor(outPath);
  if (within(out, root)) throw new CoreError("invalid_input", "the export folder must be outside the project folder");
  try {
    const st = lstatSync(out);
    if (!st.isDirectory()) throw new CoreError("conflict", "the export target exists and is not a folder");
    if (readdirSync(out).length) throw new CoreError("conflict", "the export folder must be empty or not exist");
  } catch (e) {
    if (e instanceof CoreError) throw e;
    mkdirSync(out, { recursive: true, mode: 0o755 });
  }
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
  return { out, files: written };
}

const summary = (ctx: Ctx, project: ProjectRow) => {
  const state = projectState(ctx, project.id);
  return {
    id: state.project.id, name: state.project.name, root: state.project.root, rev: state.project.rev,
    boards: state.boards.filter(b => !b.incoming).length, index_error: state.project.indexError,
  };
};

const boardSet = z.object({
  id: projectId,
  board: boardId,
  expect_rev: expectRev,
  title: z.string().max(256).optional(),
  x: z.number().finite().optional(),
  y: z.number().finite().optional(),
  w: z.number().finite().positive().optional(),
  h: z.number().finite().positive().optional(),
  section: z.string().max(128).nullable().optional(),
  viewport: z.enum(["phone", "tablet", "desktop"]).nullable().optional(),
  status: z.enum(BOARD_STATUSES).optional(),
  variant_of: boardId.nullable().optional(),
});

export const canvasOps: Record<string, OpDef> = {
  "canvas.project.list": op({
    description: "List the open design canvas projects: id, name, folder, revision, number of base boards and the index error. Executors see only projects inside their own worktree.",
    params: z.object({}),
    handler: (ctx) => {
      const worktree = executorWorktree(ctx);
      const projects = listProjects(ctx).filter(p => {
        if (worktree === null) return true;
        const real = realRootOf(p.root);
        return real !== null && within(real, worktree);
      });
      return { projects: projects.map(p => summary(ctx, p)) };
    },
  }),
  "canvas.project.open": op({
    description: "Open a design canvas project folder (one containing canvas.json) by absolute path; idempotent. The repository and relative path come from the git toplevel. Executors may open only paths inside their own worktree.",
    params: z.object({ path: absPath }),
    handler: async (ctx, p) => {
      assertCanvasPathAllowed(ctx, p.path);
      let root: string;
      try { root = realpathSync(p.path); } catch { throw new CoreError("not_found", "project folder not found"); }
      if (!statSync(root).isDirectory()) throw new CoreError("invalid_input", "project path must be a folder");
      const project = openRoot(ctx, root);
      return settled(ctx, project.id);
    },
  }),
  "canvas.project.create": op({
    description: "Create a design canvas project: writes an empty canvas.json in the folder (created if missing) and opens it. Refuses a folder that already has canvas.json with conflict.",
    params: z.object({ path: absPath, name: z.string().trim().min(1).max(128) }),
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
      writeProjectIndex(ctx, project.id, project.rev, { v: 1, name: p.name, boards: [] }, root);
      return settled(ctx, project.id);
    },
  }),
  "canvas.project.get": op({
    description: "A canvas project's state (project row, views and boards, incoming ones included) plus preview_base, the token path its boards are served under.",
    params: z.object({ id: projectId }),
    handler: (ctx, p) => {
      requireProject(ctx, p.id);
      const state = projectState(ctx, p.id);
      return { ...state, preview_base: previewBase(state.project) };
    },
  }),
  "canvas.project.close": op({
    description: "Close a canvas project: it leaves the list and its preview token stops working. Files, revisions and the id are kept; opening the folder again reuses the id.",
    params: z.object({ id: projectId }),
    handler: async (ctx, p) => {
      requireProject(ctx, p.id);
      closeProject(ctx, p.id);
      forgetProjectState(ctx, p.id);
      await publish(ctx, [{ type: "entity", data: { kind: "canvas_project", id: p.id, removed: true } }]);
      return { closed: true };
    },
  }),
  "canvas.project.export": op({
    description: "Copy canvas.json, the boards it lists and the assets folder (default system/) into out, which must be outside the project and empty or absent. Nothing else is copied; links are not followed.",
    params: z.object({ id: projectId, out: absPath }),
    handler: (ctx, p) => {
      const { root } = requireProjectFiles(ctx, p.id);
      assertCanvasPathAllowed(ctx, p.out);
      return exportProject(root, p.out);
    },
  }),
  "canvas.board.list": op({
    description: "A canvas project's boards: base boards and incoming boards from task views.",
    params: z.object({ id: projectId }),
    handler: (ctx, p) => {
      requireProject(ctx, p.id);
      return { boards: projectState(ctx, p.id).boards };
    },
  }),
  "canvas.board.get": op({
    description: "One board in a view (default base) plus preview_url.",
    params: z.object({ id: projectId, board: boardId, view: view.optional() }),
    handler: (ctx, p) => {
      requireProject(ctx, p.id);
      const state = projectState(ctx, p.id);
      const wanted = p.view ?? BASE_VIEW;
      const board = state.boards.find(b => b.id === p.board && b.view === wanted);
      if (!board) throw new CoreError("not_found", `unknown board ${p.board} in view ${wanted}`);
      return { ...board, preview_url: previewUrl(state.project, board) };
    },
  }),
  "canvas.board.set": op({
    description: "Change a board's index entry: title, position, size, section, viewport, status or variant_of (null clears the optional ones). Takes expect_rev; a stale revision returns conflict. Status approved needs the human participant.",
    params: boardSet,
    handler: async (ctx, p, deps) => {
      const { project, root } = requireProjectFiles(ctx, p.id);
      assertCanvasCall(ctx, "canvas.board.set", p, deps);
      const index = currentIndex(ctx, project, root, p.expect_rev);
      const entry = { ...findEntry(index, p.board) };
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
      writeProjectIndex(ctx, p.id, p.expect_rev, next, root);
      return settled(ctx, p.id);
    },
  }),
  "canvas.board.remove": op({
    description: "Remove a board from the index; its file stays. Boards that were variants of it lose variant_of. Takes expect_rev.",
    params: z.object({ id: projectId, board: boardId, expect_rev: expectRev }),
    handler: async (ctx, p) => {
      const { project, root } = requireProjectFiles(ctx, p.id);
      const index = currentIndex(ctx, project, root, p.expect_rev);
      findEntry(index, p.board);
      const boards = index.boards.filter(b => b.id !== p.board).map(b => {
        if (b.variantOf !== p.board) return b;
        const { variantOf: _gone, ...rest } = b;
        return rest;
      });
      writeProjectIndex(ctx, p.id, p.expect_rev, validIndex({ ...index, boards }), root);
      return settled(ctx, p.id);
    },
  }),
  "canvas.board.revisions": op({
    description: "Recorded revisions of a board's file (content hash, author, time), oldest first; optionally one view only.",
    params: z.object({ id: projectId, board: boardId, view: view.optional() }),
    handler: (ctx, p) => {
      requireProject(ctx, p.id);
      const state = projectState(ctx, p.id);
      const board = state.boards.find(b => b.id === p.board && (p.view === undefined ? b.view === BASE_VIEW : b.view === p.view))
        ?? (p.view === undefined ? state.boards.find(b => b.id === p.board) : undefined);
      if (!board) throw new CoreError("not_found", `unknown board ${p.board}`);
      return { revisions: listRevisions(ctx, p.id, board.file, p.view) };
    },
  }),
  "canvas.board.restore": op({
    description: "Write a recorded revision of a board back to its file in the base view, atomically, and record it as a new revision by restore. Takes expect_rev.",
    params: z.object({ id: projectId, board: boardId, hash, expect_rev: expectRev }),
    handler: async (ctx, p) => {
      const { project, root } = requireProjectFiles(ctx, p.id);
      const index = currentIndex(ctx, project, root, p.expect_rev);
      const entry = findEntry(index, p.board);
      // Base-view revisions only: a task's content reaches base by review and merge (ruling R15).
      if (!listRevisions(ctx, p.id, entry.file, BASE_VIEW).some(r => r.hash === p.hash)) {
        throw new CoreError("not_found", `no base revision ${p.hash} of ${entry.file}`);
      }
      const bytes = readBlob(ctx, p.hash);
      if (!bytes) throw new CoreError("not_found", `revision ${p.hash} content is missing`);
      const dest = resolveInProject(root, entry.file);
      bumpProject(ctx, p.id, p.expect_rev);
      writeAtomic(dest, bytes);
      recordRevision(ctx, { projectId: p.id, view: BASE_VIEW, file: entry.file, hash: p.hash, author: "restore", at: Date.now() }, bytes);
      return settled(ctx, p.id);
    },
  }),
};
