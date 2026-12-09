// The pictures of a comparison (phase 5), by id: a built screen's picture and the board's at the same size. The canvas page names a
// picture by an opaque id under its project (`GET /v3/canvas/<project>/shots/<id>`); this index is the only way from an id to a file,
// so an id never reaches a path the page chose, and an id of another project is unknown here.
import { closeSync, mkdirSync, openSync, readFileSync, realpathSync, renameSync, statSync, unlinkSync, writeFileSync } from "node:fs";
import { randomBytes } from "node:crypto";
import { dirname, join, sep } from "node:path";
import type { Ctx } from "../types";

export const SHOT_ID = /^shot_[0-9a-f]{12}$/;
/** Where the pictures of a project's comparisons are kept: under PACER_HOME/canvas, in the folders the service keeps them in. */
const canvasDir = (pacerHome: string): string => join(pacerHome, "canvas");
const indexPath = (pacerHome: string, projectId: string): string => join(canvasDir(pacerHome), "built", projectId, "shots.json");

interface Entry { path: string; board: string; view: string; role: "built" | "board" }
/** `at` is the stored result's `at`: the pictures belong to that run of verify and to no other. */
interface Latest { built: string | null; board: string | null; viewport: { w: number; h: number }; theme: "light" | "dark"; at: number }
/** The last verify that failed before it made a result: what was asked and why it did not happen. */
export interface Attempt {
  url: string; code: string; message: string; hint?: string; at: number; limitMs?: number; limit?: string;
  /** The task (or checkout) view whose agent made the attempt, when it is kept on the base board (P3-R39). */
  from?: string;
}
interface Index { v: 1; shots: Record<string, Entry>; latest: Record<string, Latest>; attempts?: Record<string, Attempt> }

// Scans read this file on every board event, so it is parsed again only when it changed on disk.
const cache = new Map<string, { stamp: string; index: Index }>();
function read(pacerHome: string, projectId: string): Index {
  const path = indexPath(pacerHome, projectId);
  try {
    const st = statSync(path), stamp = `${st.mtimeMs}:${st.size}`, hit = cache.get(path);
    if (hit?.stamp === stamp) return structuredClone(hit.index);
    const raw = JSON.parse(readFileSync(path, "utf8")) as Index;
    if (raw?.v === 1 && raw.shots && typeof raw.shots === "object" && raw.latest && typeof raw.latest === "object") { cache.set(path, { stamp, index: raw }); return structuredClone(raw); }
  } catch { /* none yet, or unreadable: start again */ }
  return { v: 1, shots: {}, latest: {}, attempts: {} };
}
function write(pacerHome: string, projectId: string, index: Index): void {
  const path = indexPath(pacerHome, projectId);
  mkdirSync(dirname(path), { recursive: true, mode: 0o700 });
  const tmp = `${path}.${process.pid}.${randomBytes(6).toString("hex")}.tmp`, fd = openSync(tmp, "wx", 0o600);
  try {
    try { writeFileSync(fd, JSON.stringify(index)); } finally { closeSync(fd); }
    renameSync(tmp, path);
  } catch (error) { try { unlinkSync(tmp); } catch { /* never made */ } throw error; }
}
const rel = (pacerHome: string, file: string): string | null => {
  const base = canvasDir(pacerHome) + sep;
  return file.startsWith(base) ? file.slice(base.length) : null;
};

/** Keeps the pictures of a verify run for a board in a view under ids (replacing, and deleting, the ones before) and returns them. `at` is the run's stored result's `at`. */
export function registerShots(ctx: Ctx, projectId: string, view: string, board: string, run: { built: string | null; board: string | null; viewport: { w: number; h: number }; theme: "light" | "dark" }, at: number): { built: string | null; board: string | null } {
  const index = read(ctx.pacerHome, projectId), key = JSON.stringify([view, board]);
  for (const [id, e] of Object.entries(index.shots)) if (e.view === view && e.board === board) {
    delete index.shots[id];
    // A built picture is this run's own file; a board picture is shared storage the screenshot cache owns.
    if (e.role === "built" && !run.built?.endsWith(e.path)) { try { unlinkSync(join(canvasDir(ctx.pacerHome), e.path)); } catch { /* already gone */ } }
  }
  delete (index.attempts ??= {})[key];
  const add = (file: string | null, role: Entry["role"]): string | null => {
    const path = file ? rel(ctx.pacerHome, file) : null;
    if (!path) return null;
    const id = `shot_${randomBytes(6).toString("hex")}`;
    index.shots[id] = { path, board, view, role };
    return id;
  };
  const ids = { built: add(run.built, "built"), board: add(run.board, "board") };
  index.latest[key] = { ...ids, viewport: run.viewport, theme: run.theme, at };
  write(ctx.pacerHome, projectId, index);
  return ids;
}

/** The ids of the latest comparison pictures of a board in a view, with the size and theme they were made at. */
export function latestShots(ctx: Ctx, projectId: string, view: string, board: string): Latest | null {
  return read(ctx.pacerHome, projectId).latest[JSON.stringify([view, board])] ?? null;
}

/** The picture file of an id of this project, or null: unknown id, a path that left the canvas folder, or no file. */
export function shotFile(ctx: Ctx, projectId: string, id: string): string | null {
  if (!SHOT_ID.test(id)) return null;
  const entry = read(ctx.pacerHome, projectId).shots[id];
  if (!entry || !/\.png$/.test(entry.path) || entry.path.split(/[\\/]/).includes("..")) return null;
  try {
    const dir = realpathSync(canvasDir(ctx.pacerHome)), file = realpathSync(join(dir, entry.path));
    return file.startsWith(dir + sep) ? file : null;
  } catch { return null; }
}

/** Keeps what a failed verify was asked and why it failed, for the board in a view (replacing the one before). */
export function recordAttempt(ctx: Ctx, projectId: string, view: string, board: string, attempt: Attempt): void {
  const index = read(ctx.pacerHome, projectId);
  (index.attempts ??= {})[JSON.stringify([view, board])] = attempt;
  write(ctx.pacerHome, projectId, index);
}
/** The last failed verify of a board in a view, or null when none failed since the last result. */
export function lastAttempt(ctx: Ctx, projectId: string, view: string, board: string): Attempt | null {
  return read(ctx.pacerHome, projectId).attempts?.[JSON.stringify([view, board])] ?? null;
}
/** Every board's last failed verify of a project, by view and board: read once per scan. */
export function attemptSummaries(ctx: Ctx, projectId: string): Map<string, number> {
  return new Map(Object.entries(read(ctx.pacerHome, projectId).attempts ?? {}).map(([k, a]) => [k, a.at]));
}
