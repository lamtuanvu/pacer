// Scanning a canvas project: reads the base index and every view's board files,
// records a revision for each new content, and reports what changed since this
// process last scanned the project. Events are built from the scan result only, so
// file edits, tool calls and operations all publish through one place.
import { CoreError } from "../core/errors";
import type { Ctx } from "../types";
import { readBoardFile, readIndexFile } from "./files";
import type { BoardEntry } from "./schema";
import {
  bumpProject, canvasDatabase, getProject, listViews, recordRevision, upsertView,
  type ProjectRow, type ViewRow,
} from "./store";
import { BASE_VIEW, discoverViews, viewAuthors } from "./views";

export interface BoardState extends BoardEntry {
  view: string;
  hash: string | null;
  problem?: "missing_file" | "too_large";
  incoming: boolean;
  author?: string;
}
export interface ProjectState { project: ProjectRow; views: ViewRow[]; boards: BoardState[] }

export interface ScanResult {
  state: ProjectState;
  /** `boards` lists `<view>/<board id>` keys whose state was added, changed or removed.
   *  `index` is true when project-level state changed: the index entries, its error,
   *  the views or the project revision. */
  changed: { boards: string[]; index: boolean };
}

interface Remembered { state: ProjectState; indexBoards: BoardEntry[]; projectKey: string; boardKeys: Map<string, string> }
const remembered = new Map<string, Remembered>();
const cacheKey = (ctx: Ctx, id: string) => `${ctx.pacerHome}\0${id}`;
export const boardKey = (b: Pick<BoardState, "view" | "id">): string => `${b.view}/${b.id}`;

type Read = { hash: string; bytes: Uint8Array } | { problem: "missing_file" | "too_large" };
function readBoard(root: string, file: string): Read {
  try {
    const r = readBoardFile(root, file);
    return "tooLarge" in r ? { problem: "too_large" } : { hash: r.hash, bytes: r.bytes };
  } catch {
    // Absent, a symlink, not a regular file, or unreadable: nothing to show, and a
    // scan never fails because of one view's files.
    return { problem: "missing_file" };
  }
}

function syncViews(ctx: Ctx, projectId: string, views: ViewRow[]): void {
  const stored = listViews(ctx, projectId);
  const same = (a: ViewRow, b: ViewRow) => a.root === b.root && a.taskId === b.taskId && a.state === b.state;
  for (const v of views) {
    const old = stored.find(s => s.view === v.view);
    if (!old || !same(old, v)) upsertView(ctx, v);
  }
  const gone = stored.filter(s => !views.some(v => v.view === s.view));
  if (gone.length) {
    const del = canvasDatabase(ctx).query("DELETE FROM canvas_views WHERE project_id = ? AND view = ?");
    for (const g of gone) del.run(projectId, g.view);
  }
}

export function scanProject(ctx: Ctx, projectId: string): ScanResult {
  let project = getProject(ctx, projectId);
  if (!project) throw new CoreError("not_found", `unknown canvas project ${projectId}`);
  const prev = remembered.get(cacheKey(ctx, projectId));
  const views = discoverViews(ctx, project);
  syncViews(ctx, projectId, views);
  const base = views.find(v => v.view === BASE_VIEW)!;
  const now = Date.now();
  // A plain read first, so an unchanged board takes no write lock on the shared store;
  // recordRevision re-checks inside its own transaction.
  const latest = canvasDatabase(ctx).query<{ hash: string }, [string, string, string]>(
    "SELECT hash FROM canvas_revisions WHERE project_id = ? AND view = ? AND file = ? ORDER BY seq DESC LIMIT 1");
  const record = (view: string, file: string, hash: string, author: string, bytes: Uint8Array) => {
    if (latest.get(projectId, view, file)?.hash === hash) return;
    recordRevision(ctx, { projectId, view, file, hash, author, at: now }, bytes);
  };

  // Index: a missing or malformed canvas.json keeps the last good entries.
  let indexBoards = prev?.indexBoards ?? [];
  let indexError = project.indexError;
  if (base.state === "ok") {
    const index = readIndexFile(base.root);
    if (index.ok) {
      indexBoards = index.index.boards;
      indexError = null;
    } else {
      indexError = index.error === "missing" ? "canvas.json is missing" : index.error;
    }
  }
  if (indexError !== project.indexError) project = bumpProject(ctx, projectId, undefined, { indexError });

  const boards: BoardState[] = [];
  for (const entry of indexBoards) {
    const r: Read = base.state === "ok" ? readBoard(base.root, entry.file) : { problem: "missing_file" };
    if ("hash" in r) {
      record(BASE_VIEW, entry.file, r.hash, "file", r.bytes);
      boards.push({ ...entry, view: BASE_VIEW, hash: r.hash, incoming: false });
    } else {
      boards.push({ ...entry, view: BASE_VIEW, hash: null, problem: r.problem, incoming: false });
    }
  }

  // Task views: boards that exist only there, or differ from base, are incoming.
  const authors = viewAuthors(ctx, views);
  for (const view of views) {
    if (view.view === BASE_VIEW || view.state !== "ok") continue;
    const author = authors.get(view.view) ?? "task";
    const index = readIndexFile(view.root);
    const entries = index.ok ? index.index.boards : indexBoards;
    for (const entry of entries) {
      const r = readBoard(view.root, entry.file);
      if ("problem" in r && r.problem === "missing_file") continue;
      const same = boards.find(b => b.id === entry.id && b.file === entry.file);
      if ("hash" in r ? same?.hash === r.hash : same?.problem === "too_large") continue;
      if ("hash" in r) {
        record(view.view, entry.file, r.hash, author, r.bytes);
        boards.push({ ...entry, view: view.view, hash: r.hash, incoming: true, author });
      } else {
        boards.push({ ...entry, view: view.view, hash: null, problem: r.problem, incoming: true, author });
      }
    }
  }

  const state: ProjectState = { project, views, boards };
  const boardKeys = new Map(boards.map(b => [boardKey(b), JSON.stringify(b)]));
  const projectKey = JSON.stringify([project.name, project.root, project.rev, project.indexError, indexBoards, views]);
  const changedBoards = [...boardKeys].filter(([k, v]) => prev?.boardKeys.get(k) !== v).map(([k]) => k);
  for (const k of prev?.boardKeys.keys() ?? []) if (!boardKeys.has(k)) changedBoards.push(k);
  remembered.set(cacheKey(ctx, projectId), { state, indexBoards, projectKey, boardKeys });
  return { state, changed: { boards: changedBoards, index: prev?.projectKey !== projectKey } };
}

/** The last scan result in this process. Scans once when there is none yet. */
export function projectState(ctx: Ctx, projectId: string): ProjectState {
  const last = remembered.get(cacheKey(ctx, projectId));
  if (!last) return scanProject(ctx, projectId).state;
  return { ...last.state, project: getProject(ctx, projectId) ?? last.state.project };
}

/** Forget remembered scans (a closed project, or tests). */
export function forgetProjectState(ctx: Ctx, projectId?: string): void {
  if (projectId !== undefined) { remembered.delete(cacheKey(ctx, projectId)); return; }
  for (const k of [...remembered.keys()]) if (k.startsWith(`${ctx.pacerHome}\0`)) remembered.delete(k);
}
