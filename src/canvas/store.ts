// Design canvas persistence, in the existing task store (ARCH-16): projects, per-view
// roots and an append-only revision log. Blobs are content-addressed under
// PACER_HOME/canvas/blobs/<hh>/<hash>, written atomically, 0600 in 0700 directories (SEC-7).
import type { Database } from "bun:sqlite";
import { createHash, randomBytes } from "node:crypto";
import { closeSync, constants, existsSync, mkdirSync, openSync, readFileSync, renameSync, unlinkSync, writeSync } from "node:fs";
import { join } from "node:path";
import { taskDatabase } from "../tasks/store";
import { CoreError } from "../core/errors";
import type { Ctx } from "../types";

export interface ProjectRow {
  id: string; root: string; repo: string | null; relPath: string | null; name: string;
  token: string; rev: number; openedAt: number; indexError: string | null;
  /** sha256 of the canvas.json last written by pacer or seen by a scan; null before either. */
  indexHash: string | null;
}
export interface ViewRow { projectId: string; view: string; root: string; taskId: string | null; state: "ok" | "missing" }
export interface RevisionRow { projectId: string; view: string; file: string; hash: string; author: string; at: number }

const BASE32 = "abcdefghijklmnopqrstuvwxyz234567";
const HASH = /^[0-9a-f]{64}$/;

let ready = new WeakSet<Database>();
/** Test-only: forget schema-init so the next `canvasDatabase` re-runs the DDL. */
export function resetCanvasSchemaReadyForTests(): void {
  ready = new WeakSet();
}

export function canvasDatabase(ctx: Ctx): Database {
  const db = taskDatabase(ctx);
  if (ready.has(db)) return db;
  db.transaction(() => {
    db.exec(`
      CREATE TABLE IF NOT EXISTS canvas_projects(
        id TEXT PRIMARY KEY, root TEXT NOT NULL UNIQUE, repo TEXT NULL, rel_path TEXT NULL, name TEXT NOT NULL,
        token TEXT NULL, rev INTEGER NOT NULL DEFAULT 0, opened_at REAL NOT NULL, index_error TEXT NULL);
      CREATE TABLE IF NOT EXISTS canvas_views(
        project_id TEXT NOT NULL, view TEXT NOT NULL, root TEXT NOT NULL, task_id TEXT NULL, state TEXT NOT NULL,
        PRIMARY KEY(project_id, view));
      CREATE TABLE IF NOT EXISTS canvas_revisions(
        seq INTEGER PRIMARY KEY AUTOINCREMENT, project_id TEXT NOT NULL, view TEXT NOT NULL, file TEXT NOT NULL,
        hash TEXT NOT NULL, author TEXT NOT NULL, at REAL NOT NULL);
      CREATE INDEX IF NOT EXISTS canvas_revisions_file ON canvas_revisions(project_id, file, view, seq);
    `);
    const columns = db.query<{ name: string }, []>("PRAGMA table_info(canvas_projects)").all().map(c => c.name);
    if (!columns.includes("index_hash")) db.exec("ALTER TABLE canvas_projects ADD COLUMN index_hash TEXT NULL");
  }).immediate();
  ready.add(db);
  return db;
}

export function newProjectId(): string {
  let id = "cnv_";
  for (const byte of randomBytes(10)) id += BASE32[byte % 32];
  return id;
}

const newToken = (): string => randomBytes(32).toString("hex");

type RawProject = {
  id: string; root: string; repo: string | null; rel_path: string | null; name: string;
  token: string | null; rev: number; opened_at: number; index_error: string | null; index_hash: string | null;
};
const toProject = (r: RawProject): ProjectRow => ({
  id: r.id, root: r.root, repo: r.repo, relPath: r.rel_path, name: r.name,
  token: r.token ?? "", rev: r.rev, openedAt: r.opened_at, indexError: r.index_error,
  indexHash: r.index_hash ?? null,
});

export function getProject(ctx: Ctx, id: string): ProjectRow | null {
  const r = canvasDatabase(ctx).query<RawProject, [string]>("SELECT * FROM canvas_projects WHERE id = ?").get(id);
  return r ? toProject(r) : null;
}

export function listProjects(ctx: Ctx): ProjectRow[] {
  return canvasDatabase(ctx).query<RawProject, []>("SELECT * FROM canvas_projects WHERE token IS NOT NULL ORDER BY opened_at, id").all().map(toProject);
}

/** Idempotent on root. A closed project keeps its id and gets a fresh token. */
export function openProject(ctx: Ctx, input: { root: string; repo: string | null; relPath: string | null; name: string }): ProjectRow {
  const db = canvasDatabase(ctx);
  return db.transaction((): ProjectRow => {
    const existing = db.query<RawProject, [string]>("SELECT * FROM canvas_projects WHERE root = ?").get(input.root);
    if (existing?.token) return toProject(existing);
    if (existing) {
      db.query("UPDATE canvas_projects SET token = ?, repo = ?, rel_path = ?, name = ?, opened_at = ? WHERE id = ?")
        .run(newToken(), input.repo, input.relPath, input.name, Date.now(), existing.id);
      return toProject(db.query<RawProject, [string]>("SELECT * FROM canvas_projects WHERE id = ?").get(existing.id)!);
    }
    const id = newProjectId();
    db.query("INSERT INTO canvas_projects(id, root, repo, rel_path, name, token, rev, opened_at, index_error) VALUES(?,?,?,?,?,?,0,?,NULL)")
      .run(id, input.root, input.repo, input.relPath, input.name, newToken(), Date.now());
    return toProject(db.query<RawProject, [string]>("SELECT * FROM canvas_projects WHERE id = ?").get(id)!);
  }).immediate();
}

/** Drops the views and the token; the project row and its revisions stay. */
export function closeProject(ctx: Ctx, id: string): void {
  const db = canvasDatabase(ctx);
  db.transaction(() => {
    db.query("DELETE FROM canvas_views WHERE project_id = ?").run(id);
    db.query("UPDATE canvas_projects SET token = NULL WHERE id = ?").run(id);
  }).immediate();
}

export function bumpProject(ctx: Ctx, id: string, expectRev: number | undefined, patch?: { indexError?: string | null; indexHash?: string | null }): ProjectRow {
  const db = canvasDatabase(ctx);
  return db.transaction((): ProjectRow => {
    const cur = db.query<RawProject, [string]>("SELECT * FROM canvas_projects WHERE id = ?").get(id);
    if (!cur) throw new CoreError("not_found", `unknown canvas project ${id}`);
    if (expectRev !== undefined && cur.rev !== expectRev) {
      throw new CoreError("conflict", `canvas project ${id} is at revision ${cur.rev}, not ${expectRev}`);
    }
    const indexError = patch && "indexError" in patch ? patch.indexError ?? null : cur.index_error;
    const indexHash = patch && "indexHash" in patch ? patch.indexHash ?? null : cur.index_hash;
    db.query("UPDATE canvas_projects SET rev = rev + 1, index_error = ?, index_hash = ? WHERE id = ?").run(indexError, indexHash, id);
    return toProject(db.query<RawProject, [string]>("SELECT * FROM canvas_projects WHERE id = ?").get(id)!);
  }).immediate();
}

/** Records the index hash without moving the revision. */
export function setIndexHash(ctx: Ctx, id: string, hash: string | null): void {
  canvasDatabase(ctx).query("UPDATE canvas_projects SET index_hash = ? WHERE id = ?").run(hash, id);
}

export function upsertView(ctx: Ctx, row: ViewRow): void {
  canvasDatabase(ctx).query(
    `INSERT INTO canvas_views(project_id, view, root, task_id, state) VALUES(?,?,?,?,?)
     ON CONFLICT(project_id, view) DO UPDATE SET root = excluded.root, task_id = excluded.task_id, state = excluded.state`,
  ).run(row.projectId, row.view, row.root, row.taskId, row.state);
}

export function listViews(ctx: Ctx, projectId: string): ViewRow[] {
  return canvasDatabase(ctx)
    .query<{ project_id: string; view: string; root: string; task_id: string | null; state: "ok" | "missing" }, [string]>(
      "SELECT * FROM canvas_views WHERE project_id = ? ORDER BY view")
    .all(projectId)
    .map(r => ({ projectId: r.project_id, view: r.view, root: r.root, taskId: r.task_id, state: r.state }));
}

const blobDir = (ctx: Ctx, hash: string): string => join(ctx.pacerHome, "canvas", "blobs", hash.slice(0, 2));

function writeBlob(ctx: Ctx, hash: string, bytes: Uint8Array): void {
  const dir = blobDir(ctx, hash);
  const dest = join(dir, hash);
  if (existsSync(dest)) return;
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  const tmp = join(dir, `${hash}.tmp-${process.pid}-${randomBytes(4).toString("hex")}`);
  const fd = openSync(tmp, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL, 0o600);
  try {
    let off = 0;
    while (off < bytes.length) off += writeSync(fd, bytes, off, bytes.length - off);
  } catch (e) {
    closeSync(fd);
    unlinkSync(tmp);
    throw e;
  }
  closeSync(fd);
  renameSync(tmp, dest);
}

/** Appends a revision unless the latest one for (project, view, file) has the same hash. */
export function recordRevision(ctx: Ctx, row: RevisionRow, bytes: Uint8Array): boolean {
  if (!HASH.test(row.hash) || createHash("sha256").update(bytes).digest("hex") !== row.hash) {
    throw new CoreError("invalid_input", "revision hash does not match its bytes");
  }
  const db = canvasDatabase(ctx);
  return db.transaction((): boolean => {
    const last = db.query<{ hash: string }, [string, string, string]>(
      "SELECT hash FROM canvas_revisions WHERE project_id = ? AND view = ? AND file = ? ORDER BY seq DESC LIMIT 1",
    ).get(row.projectId, row.view, row.file);
    if (last?.hash === row.hash) return false;
    writeBlob(ctx, row.hash, bytes);
    db.query("INSERT INTO canvas_revisions(project_id, view, file, hash, author, at) VALUES(?,?,?,?,?,?)")
      .run(row.projectId, row.view, row.file, row.hash, row.author, row.at);
    return true;
  }).immediate();
}

export function listRevisions(ctx: Ctx, projectId: string, file: string, view?: string): RevisionRow[] {
  const db = canvasDatabase(ctx);
  const sql = `SELECT project_id, view, file, hash, author, at FROM canvas_revisions WHERE project_id = ? AND file = ?${view === undefined ? "" : " AND view = ?"} ORDER BY seq`;
  const rows = db.query<{ project_id: string; view: string; file: string; hash: string; author: string; at: number }, string[]>(sql)
    .all(...(view === undefined ? [projectId, file] : [projectId, file, view]));
  return rows.map(r => ({ projectId: r.project_id, view: r.view, file: r.file, hash: r.hash, author: r.author, at: r.at }));
}

export function readBlob(ctx: Ctx, hash: string): Uint8Array | null {
  if (!HASH.test(hash)) return null;
  try {
    return new Uint8Array(readFileSync(join(blobDir(ctx, hash), hash)));
  } catch {
    return null;
  }
}
