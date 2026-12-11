// Scanning a canvas project: reads the base index and every view's board files,
// records a revision for each new content, and reports what changed since this
// process last scanned the project. Events are built from the scan result only
// (scanEvents) and published by publishScan, which rescans inside the outbox lock: the
// worker's watcher and request-thread reads each keep their own diff memory, and the
// lock orders them, so no thread publishes an older state after a newer one.
import { lstatSync } from "node:fs";
import { createHash } from "node:crypto";
import { CoreError } from "../core/errors";
import { publish as publishOutbox } from "../link/publish";
import type { Ctx } from "../types";
import { readBoardFile, readIndexFile, resolveInProject, writeIndexFile } from "./files";
import { assertNotExport } from "./export-info";
import { readHandoff, type HandoffSummary } from "./handoff-state";
import { attemptSummaries } from "./shots";
import { readGate, verifySummaries, type Gate, type VerifySummary } from "./findings";
import { keyer } from "./report-key";
import { parseIndex, type BoardEntry, type CanvasIndex } from "./schema";
import {
  bumpProject, canvasDatabase, getProject, listApprovals, listRevisions, listRunApprovals, listViews, recordRevision, saveViewIndex, setIndexHash, upsertView,
  viewIndex, type ProjectRow, type ViewRow,
} from "./store";
import { BASE_VIEW, buildStepView, checkoutBranch, discoverViews, isDirectory, runCopy, runOfView, settleBaseRoot, viewAuthors } from "./views";

export interface BoardState extends BoardEntry {
  view: string;
  hash: string | null;
  problem?: "missing_file" | "too_large";
  incoming: boolean;
  author?: string;
  /** Set when the file says `approved` but no person's approval matches this content: the board is shown as `ready`. */
  status_note?: string;
  /** The latest comparison of a built screen with this board (`verify` of the design plugin); `stale` once the board changed after it. */
  verify?: VerifySummary;
  /** The handoff written for this board (base view only): when, and whether the board has changed since. */
  handoff?: HandoffSummary;
  /** A verify of this board failed before it made a result (when): the Build tab reads why. */
  attempt?: { at: number };
}

/** Why a board whose file says ready or approved is shown as draft: blocking findings are open for this content and the person has not overridden them. */
export const blockedNote = (open: number): string =>
  `${open} blocking finding${open === 1 ? "" : "s"} open: fix ${open === 1 ? "it" : "them"} or have the person override`;

/** Why a board whose file says ready or approved is shown as draft while its changed content waits for a check. */
export const CHECKING_NOTE = "checking: ready waits until the check plugins have looked at this content";

/** Why a board whose file says approved is shown as ready (ADR 0033 decision 8). */
export const APPROVAL_NOTES = {
  file: "approved in file, not by a person",
  lapsed: "approval lapsed: the board changed after the person approved it",
  task: "approved in the task's file, not by a person",
} as const;

/**
 * The status a board is shown with. `approved` counts only in the base view and only while a
 * person's recorded approval matches the board's current content; a content change lapses it.
 * Whatever the file says, `ready` and `approved` are shown as `draft` while blocking findings are open for
 * this content and no person overrode them: writing the status into canvas.json does not pass the gate.
 */
function shownStatus(entry: BoardEntry, view: string, hash: string | null, approvals: Map<string, string>, gate: Gate): Pick<BoardState, "status" | "status_note"> | Record<string, never> {
  let shown: Pick<BoardState, "status" | "status_note"> | Record<string, never> = {};
  // A design run's own copy holds what the person approved at its review: the service's record of that approval (canvas_run_approvals, passed
  // in as `approvals` for that view) is the board's status there,
  // whatever the run's canvas.json says (the agents wrote it, and nobody writes into the run's worktree).
  if (runOfView(view) !== null && hash !== null && approvals.get(entry.id) === hash) shown = { status: "approved" };
  else if (entry.status === "approved" && !(view === BASE_VIEW && hash !== null && approvals.get(entry.id) === hash)) {
    const note = view.startsWith("task:") ? APPROVAL_NOTES.task
      : view === BASE_VIEW && approvals.has(entry.id) ? APPROVAL_NOTES.lapsed : APPROVAL_NOTES.file;
    shown = { status: "ready", status_note: note };
  }
  const status = "status" in shown ? shown.status : entry.status;
  const open = (status === "ready" || status === "approved") && hash !== null ? gate.open(view, entry.id, entry.file, hash) : 0;
  if (open > 0) return { status: "draft", status_note: blockedNote(open) };
  // The content changed after the last check: ready waits for the next one rather than trusting a file an agent wrote.
  if ((status === "ready" || status === "approved") && hash !== null && gate.unchecked(view, entry.id, entry.file, hash)) return { status: "draft", status_note: CHECKING_NOTE };
  return shown;
}
/** A section of the index, in index order: boards name it in `section`. */
export interface SectionState { id: string; title: string }
/** `sections` come from the last good index; `branch` is the base checkout's branch, null when detached or not in git. */
export interface ProjectState { project: ProjectRow; views: ViewRow[]; boards: BoardState[]; sections: SectionState[]; branch: string | null;
  /** Views the canvas never shows (a build run's steps): the service reads them (a build's verify renders its board there); `shownState` drops them. */
  hiddenViews?: string[] }

/** The state as the canvas gets it: without the views it never shows, or their boards. */
export function shownState(state: ProjectState): ProjectState {
  const { hiddenViews, ...rest } = state;
  if (!hiddenViews?.length) return rest;
  const hidden = new Set(hiddenViews);
  return { ...rest, views: rest.views.filter(v => !hidden.has(v.view)), boards: rest.boards.filter(b => !hidden.has(b.view)) };
}

export interface ScanResult {
  state: ProjectState;
  /** `boards` lists `<view>/<board id>` keys whose state was added, changed or removed.
   *  `index` is true when project-level state changed: the index entries, its error,
   *  the views or the project revision. */
  changed: { boards: string[]; index: boolean };
}

export type CanvasEvent = {
  type: "entity";
  data: { kind: "canvas_project" | "canvas_board"; id: string; value?: unknown; removed?: true };
};

/** `dirty`: the last diff was not published, so the next scan reports everything again. */
interface Remembered {
  state: ProjectState; indexBoards: BoardEntry[]; indexSections: SectionState[]; projectKey: string; boardKeys: Map<string, string>;
  /** Board keys this scan reported removed, carried while undelivered. */
  removed: string[]; dirty: boolean;
}
const remembered = new Map<string, Remembered>();
const cacheKey = (ctx: Ctx, id: string) => `${ctx.pacerHome}\0${id}`;
export const boardKey = (b: Pick<BoardState, "view" | "id">): string => `${b.view}/${b.id}`;

const INDEX_FILE = "canvas.json";
const sha256 = (data: Uint8Array | string): string => createHash("sha256").update(data).digest("hex");

// Unchanged files are not re-read: a file's identity, size and change times stand in
// for its content until any of them moves. Bounded; cleared when it grows too large.
const SIG_CACHE_MAX = 20_000;
const sigCache = new Map<string, { sig: string; read: Read; index?: IndexRead }>();
function signature(path: string): string | null {
  try {
    const st = lstatSync(path, { bigint: true });
    return st.isFile() ? `${st.dev}:${st.ino}:${st.size}:${st.mtimeNs}:${st.ctimeNs}` : null;
  } catch {
    return null;
  }
}

/** `load` returns the bytes for `hash`, or null when the file has changed since. */
type Read = { hash: string; load: () => Uint8Array | null } | { problem: "missing_file" | "too_large" };
function readFresh(root: string, file: string): Read {
  try {
    const r = readBoardFile(root, file);
    if ("tooLarge" in r) return { problem: "too_large" };
    return { hash: r.hash, load: () => r.bytes };
  } catch {
    // Absent, a symlink, not a regular file, or unreadable: nothing to show, and a
    // scan never fails because of one view's files.
    return { problem: "missing_file" };
  }
}
function cachedRead(root: string, file: string): { read: Read; path: string | null; sig: string | null; hit: boolean } {
  let path: string | null = null;
  try { path = resolveInProject(root, file); } catch { /* outside the jail or unreadable */ }
  const sig = path ? signature(path) : null;
  const hit = path && sig ? sigCache.get(path) : undefined;
  if (hit && hit.sig === sig) return { read: hit.read, path, sig, hit: true };
  const read = readFresh(root, file);
  if (path && sig && !("problem" in read && read.problem === "missing_file")) {
    if (sigCache.size >= SIG_CACHE_MAX) sigCache.clear();
    const hash = "hash" in read ? read.hash : null;
    // Keep no bytes in the cache: a later load re-reads and checks the hash.
    const stored: Read = hash ? { hash, load: () => reload(root, file, hash) } : read;
    sigCache.set(path, { sig, read: stored });
  }
  return { read, path, sig, hit: false };
}
function reload(root: string, file: string, hash: string): Uint8Array | null {
  const r = readFresh(root, file);
  return "hash" in r && r.hash === hash ? r.load() : null;
}
const readBoard = (root: string, file: string): Read => cachedRead(root, file).read;

type IndexRead = { hash: string | null; result: { ok: true; index: CanvasIndex } | { ok: false; error: string } };
function readIndex(root: string): IndexRead {
  const { read, path, sig, hit } = cachedRead(root, INDEX_FILE);
  if (hit && path) {
    const cached = sigCache.get(path)?.index;
    if (cached) return cached;
  }
  let out: IndexRead;
  if ("problem" in read) {
    const exact = read.problem === "missing_file" ? readIndexFile(root) : null;
    const error = read.problem === "too_large" ? "canvas.json is too large"
      : exact && !exact.ok && exact.error !== "missing" ? exact.error : "canvas.json is missing";
    out = { hash: null, result: { ok: false, error } };
  } else {
    const bytes = read.load();
    out = bytes
      ? { hash: read.hash, result: parseIndex(new TextDecoder().decode(bytes)) }
      : { hash: null, result: { ok: false, error: "canvas.json changed while it was read" } };
  }
  const entry = path ? sigCache.get(path) : undefined;
  if (entry && entry.sig === sig && out.hash) entry.index = out;
  return out;
}

function syncViews(ctx: Ctx, projectId: string, views: ViewRow[]): void {
  const stored = listViews(ctx, projectId);
  const same = (a: ViewRow, b: ViewRow) => a.root === b.root && a.taskId === b.taskId && a.state === b.state && (a.indexError ?? null) === (b.indexError ?? null);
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

/**
 * Scans a project: views, index, board files and revisions. `commit: false` reports the diff
 * against this thread's memory without moving it (a read that publishes separately).
 */
export function scanProject(ctx: Ctx, projectId: string, opts: { commit?: boolean } = {}): ScanResult {
  let project = getProject(ctx, projectId);
  if (!project) throw new CoreError("not_found", `unknown canvas project ${projectId}`);
  if (project.token) project = settleBaseRoot(ctx, project);
  const prev = remembered.get(cacheKey(ctx, projectId));
  const diffBase = prev && !prev.dirty ? prev : undefined;
  const views = discoverViews(ctx, project);
  const base = views.find(v => v.view === BASE_VIEW)!;
  const now = Date.now();
  // A plain read first, so an unchanged board takes no write lock on the shared store;
  // recordRevision re-checks inside its own transaction.
  const latest = canvasDatabase(ctx).query<{ hash: string }, [string, string, string]>(
    "SELECT hash FROM canvas_revisions WHERE project_id = ? AND view = ? AND file = ? ORDER BY seq DESC LIMIT 1");
  const record = (view: string, file: string, read: { hash: string; load: () => Uint8Array | null }, author: string) => {
    if (latest.get(projectId, view, file)?.hash === read.hash) return;
    const bytes = read.load();
    // Changed again since it was hashed: the next scan records the newer content.
    if (bytes) recordRevision(ctx, { projectId, view, file, hash: read.hash, author, at: now }, bytes);
  };

  // Index: a missing or malformed canvas.json keeps the last good entries (remembered by this
  // thread, else stored, so a restart keeps them too). Any change of its bytes that pacer did
  // not write itself (writeProjectIndex) moves `rev`.
  const stored = prev ? null : viewIndex(ctx, projectId, BASE_VIEW);
  let indexBoards = prev?.indexBoards ?? stored?.boards ?? [];
  let indexSections = prev?.indexSections ?? (stored?.sections ?? []).map(({ id, title }) => ({ id, title }));
  // A base folder not created yet (baseNotCreated) has no index to read: it is empty, with no error.
  if (base.state === "ok" && isDirectory(base.root)) {
    const index = readIndex(base.root);
    let indexError: string | null;
    if (index.result.ok) {
      indexBoards = index.result.index.boards;
      indexSections = (index.result.index.sections ?? []).map(({ id, title }) => ({ id, title }));
      indexError = null;
      saveViewIndex(ctx, projectId, BASE_VIEW, index.result.index);
    } else {
      indexError = index.result.error;
    }
    if (index.hash !== project.indexHash || indexError !== project.indexError) {
      project = bumpProject(ctx, projectId, undefined, { indexError, indexHash: index.hash });
    }
  }

  const approvals = listApprovals(ctx, projectId);
  const gate = readGate(ctx, projectId, keyer(ctx, projectId, v => views.find(x => x.view === v)?.root));
  const verified = verifySummaries(ctx, projectId), attempts = attemptSummaries(ctx, projectId);
  /** What the latest comparison of a board says, once the board's content is known. */
  const verifyOf = (view: string, id: string, hash: string | null): { verify?: VerifySummary } => {
    const v = verified.get(JSON.stringify([view, id]));
    return v ? { verify: { matched: v.matched, mismatches: v.mismatches, at: v.at, stale: v.hash !== hash } } : {};
  };
  const attemptOf = (view: string, id: string): { attempt?: { at: number } } => { const at = attempts.get(JSON.stringify([view, id])); return at === undefined ? {} : { attempt: { at } }; };
  /**
   * The board's handoff: the one in the base view's folder (a person's own handoff), else the latest one in a task's view. A build run
   * commits its handoff on the run's branch only, so its steps' worktrees hold it and the person's folder does not; it is shown on the
   * base board, noted with the task's view.
   */
  const handoffOf = (id: string, hash: string | null): { handoff?: HandoffSummary } => {
    const own = base.state === "ok" ? readHandoff(base.root, id, hash) : null;
    if (own) return { handoff: own };
    let latest: HandoffSummary | null = null;
    for (const v of views) {
      if (!v.taskId || v.state !== "ok") continue;
      const h = readHandoff(v.root, id, hash);
      if (h && (!latest || h.at > latest.at)) latest = { ...h, from: v.view };
    }
    return latest ? { handoff: latest } : {};
  };
  const baseBoards: BoardState[] = [];
  for (const entry of indexBoards) {
    const r: Read = base.state === "ok" ? readBoard(base.root, entry.file) : { problem: "missing_file" };
    if ("hash" in r) {
      record(BASE_VIEW, entry.file, r, "file");
      baseBoards.push({ ...entry, view: BASE_VIEW, hash: r.hash, incoming: false, ...shownStatus(entry, BASE_VIEW, r.hash, approvals, gate), ...verifyOf(BASE_VIEW, entry.id, r.hash), ...handoffOf(entry.id, r.hash), ...attemptOf(BASE_VIEW, entry.id) });
    } else {
      baseBoards.push({ ...entry, view: BASE_VIEW, hash: null, problem: r.problem, incoming: false, ...shownStatus(entry, BASE_VIEW, null, approvals, gate), ...verifyOf(BASE_VIEW, entry.id, null) });
    }
  }

  // Task and checkout views: boards that exist only there, or differ from base, are incoming.
  // Each view is compared with base only, so two tasks with the same new board both show. A
  // view whose own canvas.json cannot be read says so (indexError) and uses its last good
  // entries, or base's when it never had any.
  const boards = [...baseBoards];
  const authors = viewAuthors(ctx, views);
  // The step worktrees of one run, and the run's own, all start from its run branch: each board of the run is shown once, from its newest
  // copy (runCopy), so the person sees one board and comments on it reach the agent at work. Views of no run come first, in their order.
  const copies = new Map(views.map(v => [v.view, v.view === BASE_VIEW ? null : runCopy(ctx, v)] as const));
  const ordered = [...views.filter(v => !copies.get(v.view)),
    ...views.filter(v => copies.get(v.view)).sort((a, b) => copies.get(b.view)!.rank - copies.get(a.view)!.rank)];
  const shownOfRun = new Set<string>();
  // A build step's worktree is not shown on the canvas (shownState): its boards are the design the build started from, never new work. The
  // service still reads them: the build's verify renders the board in that view.
  const hidden = new Set(views.filter(v => buildStepView(ctx, v)).map(v => v.view));
  for (const view of ordered) {
    if (view.view === BASE_VIEW || view.state !== "ok") continue;
    const isRun = runOfView(view.view) !== null, copy = copies.get(view.view);
    // A run's copy is approved by the person's review of that run, kept apart from the base view's approvals.
    const seen = isRun ? listRunApprovals(ctx, projectId, view.view) : approvals;
    const author = authors.get(view.view) ?? (view.taskId ? "task" : isRun ? "run" : "checkout");
    const index = readIndex(view.root);
    let entries: BoardEntry[];
    if (index.result.ok) {
      entries = index.result.index.boards;
      view.indexError = null;
      saveViewIndex(ctx, projectId, view.view, index.result.index);
    } else {
      entries = viewIndex(ctx, projectId, view.view)?.boards ?? indexBoards;
      view.indexError = index.result.error;
    }
    for (const entry of entries) {
      const r = readBoard(view.root, entry.file);
      if ("problem" in r && r.problem === "missing_file") continue;
      const same = baseBoards.find(b => b.id === entry.id && b.file === entry.file);
      if (copy) {
        const key = `${copy.runId}\0${entry.id}`;
        if (shownOfRun.has(key)) continue;
        shownOfRun.add(key);
      }
      if ("hash" in r ? same?.hash === r.hash : same?.problem === "too_large") continue;
      if ("hash" in r) {
        record(view.view, entry.file, r, view.taskId ? author : "file");
        // A board on a run's own copy is the work of the agent that drew this content in its task's view, as the revision log says.
        const by = isRun ? listRevisions(ctx, projectId, entry.file).filter(x => x.view.startsWith("task:") && x.hash === r.hash).at(-1)?.author ?? author : author;
        boards.push({ ...entry, view: view.view, hash: r.hash, incoming: true, author: by, ...shownStatus(entry, view.view, r.hash, seen, gate), ...verifyOf(view.view, entry.id, r.hash) });
      } else {
        boards.push({ ...entry, view: view.view, hash: null, problem: r.problem, incoming: true, author, ...shownStatus(entry, view.view, null, seen, gate) });
      }
    }
  }
  for (const view of views) if (view.view !== BASE_VIEW && view.indexError === undefined) view.indexError = null;
  base.indexError = project.indexError;
  syncViews(ctx, projectId, views);

  const branch = base.state === "ok" ? checkoutBranch(base.root) : null;
  const state: ProjectState = { project, views, boards, sections: indexSections, branch, ...(hidden.size ? { hiddenViews: [...hidden] } : {}) };
  // Changes are what the canvas sees: a view that becomes hidden (a build step's, once its build is recorded) removes its boards from it.
  const boardKeys = new Map(shownState(state).boards.map(b => [boardKey(b), JSON.stringify(b)]));
  const projectKey = JSON.stringify([project.name, project.root, project.rev, project.indexError, project.sendMode, indexBoards, indexSections, branch, views]);
  const changedBoards = [...boardKeys].filter(([k, v]) => diffBase?.boardKeys.get(k) !== v).map(([k]) => k);
  // Removed boards: against the last scan, plus removals an undelivered scan reported.
  const removed = new Set([...(prev?.boardKeys.keys() ?? []), ...(prev?.dirty ? prev.removed : [])]);
  for (const k of boardKeys.keys()) removed.delete(k);
  changedBoards.push(...removed);
  if (opts.commit !== false) {
    remembered.set(cacheKey(ctx, projectId), { state, indexBoards, indexSections, projectKey, boardKeys, removed: [...removed], dirty: false });
  }
  return { state, changed: { boards: changedBoards, index: diffBase?.projectKey !== projectKey } };
}

/** Entity events for one scan: the project when project-level state changed, and
 *  each added, changed or removed board (id `<project>/<view>/<board>`). */
export function scanEvents(result: ScanResult): CanvasEvent[] {
  const { changed } = result;
  // Events carry what the canvas shows: a build step's view and its boards stay out.
  const state = shownState(result.state);
  const { project } = state;
  const events: CanvasEvent[] = [];
  if (changed.index) {
    events.push({ type: "entity", data: { kind: "canvas_project", id: project.id, value: {
      id: project.id, name: project.name, root: project.root, rev: project.rev, index_error: project.indexError,
      boards: state.boards.filter(b => !b.incoming).length, views: state.views, sections: state.sections, branch: state.branch, send_mode: project.sendMode,
    } } });
  }
  const byKey = new Map(state.boards.map(b => [boardKey(b), b]));
  for (const key of changed.boards) {
    const id = `${project.id}/${key}`;
    const board = byKey.get(key);
    events.push(board
      ? { type: "entity", data: { kind: "canvas_board", id, value: { projectId: project.id, ...board } } }
      : { type: "entity", data: { kind: "canvas_board", id, removed: true } });
  }
  return events;
}

/** The last diff of this project was not delivered: the next scan reports its whole state. */
export function markScanUnpublished(ctx: Ctx, projectId: string): void {
  const last = remembered.get(cacheKey(ctx, projectId));
  if (last) last.dirty = true;
}

/** A sender's result counts as failed when it throws, rejects, returns false or returns a publish report with errors. */
async function sent(send: () => unknown): Promise<boolean> {
  try {
    const r = await send();
    const errors = r && typeof r === "object" ? (r as { errors?: unknown }).errors : undefined;
    return r !== false && !(Array.isArray(errors) && errors.length > 0);
  } catch {
    return false;
  }
}

/** Whether a scan has anything to publish. */
const hasChanges = (r: ScanResult): boolean => r.changed.index || r.changed.boards.length > 0;

/**
 * Publishes a project's changes in order (ruling R21). `send` receives a function that scans
 * and returns the events; `publish(ctx, fn)` calls it under the outbox lock, so the diff is
 * computed and appended in one step and a slower publisher cannot append an older state after
 * a newer one. A pre-scan that leaves the diff memory alone (`pre`, or one made here) skips the
 * lock when nothing changed. A failed send marks the project for a full re-emit. Never rejects.
 * `changed` is told when the scan found something new, published or not: the thread that checks boards is
 * not the one that watches them.
 */
export async function publishScan(
  ctx: Ctx, projectId: string, send: (events: () => CanvasEvent[]) => unknown, pre?: ScanResult, changed?: (projectId: string) => void,
): Promise<boolean> {
  // A closed project has no token and nothing to publish: its events would re-add it to the app's list.
  try { if (!getProject(ctx, projectId)?.token) return true; } catch { return true; }
  let first = pre;
  if (!first) {
    try { first = scanProject(ctx, projectId, { commit: false }); } catch { return true; }
  }
  if (!hasChanges(first)) return true;
  try { changed?.(projectId); } catch { /* a listener must not stop the publish */ }
  const events = (): CanvasEvent[] => {
    try { return scanEvents(scanProject(ctx, projectId)); } catch { return []; }
  };
  const ok = await sent(() => send(events));
  if (!ok) markScanUnpublished(ctx, projectId);
  return ok;
}

/**
 * Current project state. It rescans on every read (ruling R12; cheap at phase-1 sizes,
 * and unchanged files are not re-read): a remembered scan is per thread, so serving it
 * would let one thread miss edits another thread's watcher saw. This reads disk, unlike
 * the plan's original "no disk read" note. Any diff found is published like a watcher scan.
 */
export function projectState(ctx: Ctx, projectId: string): ProjectState {
  const result = scanProject(ctx, projectId, { commit: false });
  void publishScan(ctx, projectId, events => publishOutbox(ctx, events), result);
  return result.state;
}

/**
 * Writes `canvas.json` for an operation: checks `expectRev` and moves `rev` once,
 * records the new index hash with it, then writes the file, so the next scan sees
 * pacer's own write and does not move `rev` again. Throws `conflict` on a stale rev, and
 * `not_allowed` when the folder is a read-only Claude Design export.
 * `root`: the project folder's real path as the caller already checked it; defaults to
 * the stored root.
 */
export function writeProjectIndex(ctx: Ctx, projectId: string, expectRev: number | undefined, index: CanvasIndex, root?: string, opts: { base?: boolean } = {}): ProjectRow {
  const project = getProject(ctx, projectId);
  if (!project) throw new CoreError("not_found", `unknown canvas project ${projectId}`);
  // A Claude Design export is opened read-only: its canvas.json is never replaced.
  assertNotExport(root ?? project.root);
  if (opts.base === false) {
    // Another view's canvas.json (an executor's own worktree): the project's index hash is base's.
    const bumped = bumpProject(ctx, projectId, expectRev);
    writeIndexFile(root ?? project.root, index);
    return bumped;
  }
  // The same serialization writeIndexFile uses; checked against the file below.
  const expected = sha256(`${JSON.stringify(index, null, 2)}\n`);
  const bumped = bumpProject(ctx, projectId, expectRev, { indexError: null, indexHash: expected });
  writeIndexFile(root ?? project.root, index);
  const actual = readIndex(root ?? project.root).hash;
  if (actual !== expected) {
    setIndexHash(ctx, projectId, actual);
    return { ...bumped, indexHash: actual };
  }
  return bumped;
}

/** Forget remembered scans (a closed project, or tests). */
export function forgetProjectState(ctx: Ctx, projectId?: string): void {
  if (projectId !== undefined) { remembered.delete(cacheKey(ctx, projectId)); return; }
  for (const k of [...remembered.keys()]) if (k.startsWith(`${ctx.pacerHome}\0`)) remembered.delete(k);
}
