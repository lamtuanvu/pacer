// Design canvas persistence, in the existing task store (ARCH-16): projects, per-view
// roots and an append-only revision log. Blobs are content-addressed under
// PACER_HOME/canvas/blobs/<hh>/<hash>, written atomically, 0600 in 0700 directories (SEC-7).
import type { Database } from "bun:sqlite";
import { createHash, randomBytes } from "node:crypto";
import { closeSync, constants, fsyncSync, mkdirSync, openSync, readFileSync, renameSync, unlinkSync, writeSync } from "node:fs";
import { join } from "node:path";
import { taskDatabase } from "../tasks/store";
import { getRun, workflowSchemaPresent } from "../workflow/store";
import { CoreError } from "../core/errors";
import type { Ctx } from "../types";
import { parseIndex, type CanvasIndex } from "./schema";

/**
 * A canvas project. Its identity is the repository's shared git directory plus the folder's
 * path inside the repository (`commonDir` + `relPath`), or the folder itself outside git, so
 * the same design folder opened from the main checkout or any linked worktree is one project.
 * `root` is the base view's folder: the main checkout's copy when it exists, else the folder
 * that was opened.
 */
export interface ProjectRow {
  id: string; root: string; repo: string | null; relPath: string | null; name: string;
  token: string; rev: number; openedAt: number; indexError: string | null;
  /** sha256 of the canvas.json last written by pacer or seen by a scan; null before either. */
  indexHash: string | null;
  /** The repository's shared git directory (real path); null outside git and for rows opened before it was recorded. */
  commonDir: string | null;
  /** `immediate` sends each comment as the person writes it; `batch` (the default) waits for "Send". */
  sendMode: SendMode;
}
export const SEND_MODES = ["batch", "immediate"] as const;
export type SendMode = (typeof SEND_MODES)[number];
/** `indexError`: this view's own canvas.json could not be read (its last good entries are used). */
export interface ViewRow { projectId: string; view: string; root: string; taskId: string | null; state: "ok" | "missing"; indexError?: string | null }
/** A folder of the project opened from another checkout that no task owns (a plain extra view). */
export interface CheckoutRow { projectId: string; root: string; name: string }
export interface RevisionRow { projectId: string; view: string; file: string; hash: string; author: string; at: number }

const BASE32 = "abcdefghijklmnopqrstuvwxyz234567";
const HASH = /^[0-9a-f]{64}$/;

let ready = new WeakSet<Database>();
/** Test-only: forget schema-init so the next `canvasDatabase` re-runs the DDL. */
export function resetCanvasSchemaReadyForTests(): void {
  ready = new WeakSet();
}

/**
 * Whether any canvas project was ever recorded, answered by a read that creates nothing and takes no write lock. The
 * service asks this on a timer; `canvasDatabase` runs its DDL in a write transaction, which would create the canvas
 * tables in every home that never used the canvas and wait on whoever holds the writer, in the service's main thread.
 */
export function canvasInUse(ctx: Ctx): boolean {
  const db = taskDatabase(ctx);
  return ready.has(db) || db.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'canvas_projects'").get() !== null;
}

export function canvasDatabase(ctx: Ctx): Database {
  const db = taskDatabase(ctx);
  if (ready.has(db)) return db;
  db.transaction(() => {
    const backfillBuilds = !db.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'canvas_build_boards'").get();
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
      CREATE TABLE IF NOT EXISTS canvas_checkouts(
        project_id TEXT NOT NULL, root TEXT NOT NULL, name TEXT NOT NULL, PRIMARY KEY(project_id, root));
      CREATE TABLE IF NOT EXISTS canvas_approvals(
        project_id TEXT NOT NULL, board TEXT NOT NULL, hash TEXT NOT NULL, at REAL NOT NULL, PRIMARY KEY(project_id, board));
      CREATE TABLE IF NOT EXISTS canvas_builds(
        project_id TEXT NOT NULL, board TEXT NOT NULL, run_id TEXT NOT NULL, hash TEXT NOT NULL, at REAL NOT NULL, PRIMARY KEY(project_id, board));
      -- Durable membership and host-owned verification of each board for each build.
      CREATE TABLE IF NOT EXISTS canvas_build_boards(
        run_id TEXT NOT NULL, project_id TEXT NOT NULL, board TEXT NOT NULL, hash TEXT NOT NULL, at REAL NOT NULL,
        mismatches INTEGER NULL, source_view TEXT, PRIMARY KEY(run_id, project_id, board));
      CREATE INDEX IF NOT EXISTS canvas_build_boards_project ON canvas_build_boards(project_id, board, hash);
      CREATE TABLE IF NOT EXISTS canvas_view_index(
        project_id TEXT NOT NULL, view TEXT NOT NULL, files TEXT NOT NULL, PRIMARY KEY(project_id, view));
      -- The person's approval of a design run's boards at its review, kept apart from the base view's approvals (canvas_approvals): a run's
      -- copy of a board never replaces, or makes lapse, what the person approved in their checkout.
      CREATE TABLE IF NOT EXISTS canvas_run_approvals(
        project_id TEXT NOT NULL, view TEXT NOT NULL, board TEXT NOT NULL, hash TEXT NOT NULL, at REAL NOT NULL, PRIMARY KEY(project_id, view, board));
      -- Phase 4: the run a canvas kind started for a project (canvas.kind.start), known before any of its steps touches the project.
      CREATE TABLE IF NOT EXISTS canvas_run_projects(
        project_id TEXT NOT NULL, run_id TEXT NOT NULL, at REAL NOT NULL, PRIMARY KEY(project_id, run_id));
      -- Phase 2 tables. Unlike the phase 1 tables above, their times are unix SECONDS (ctx.now), like messaging and attention.
      CREATE TABLE IF NOT EXISTS canvas_threads(
        id TEXT PRIMARY KEY, project_id TEXT NOT NULL, view TEXT NOT NULL, file TEXT NOT NULL, board TEXT NOT NULL,
        anchor TEXT NOT NULL, state TEXT NOT NULL, delivery TEXT NOT NULL, addressed_by TEXT NULL, addressed_revision TEXT NULL, sent_to TEXT NULL, batch_id TEXT NULL, addressed_batch TEXT NULL,
        rev INTEGER NOT NULL DEFAULT 0, published_rev INTEGER NOT NULL DEFAULT -1, created_at REAL NOT NULL, updated_at REAL NOT NULL);
      CREATE INDEX IF NOT EXISTS canvas_threads_project ON canvas_threads(project_id, created_at);
      CREATE TABLE IF NOT EXISTS canvas_comments(
        id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, author TEXT NOT NULL, text TEXT NOT NULL, at REAL NOT NULL,
        revision TEXT NULL, seq INTEGER NOT NULL, sent INTEGER NOT NULL DEFAULT 0, delivered INTEGER NOT NULL DEFAULT 0,
        batch_id TEXT NULL, request_id TEXT NULL);
      CREATE INDEX IF NOT EXISTS canvas_comments_request ON canvas_comments(request_id) WHERE request_id IS NOT NULL;
      CREATE INDEX IF NOT EXISTS canvas_comments_thread ON canvas_comments(thread_id, seq);
      CREATE TABLE IF NOT EXISTS canvas_batches(
        id TEXT PRIMARY KEY, project_id TEXT NOT NULL, view TEXT NOT NULL, thread_ids TEXT NOT NULL, path TEXT NULL,
        target TEXT NULL, sender TEXT NOT NULL, state TEXT NOT NULL, error TEXT NULL, at REAL NOT NULL, delivered_at REAL NULL, claimed_at REAL NULL,
        handed_to TEXT NULL, handed_at REAL NULL);
      CREATE TABLE IF NOT EXISTS canvas_attachments(
        project_id TEXT NOT NULL, view TEXT NOT NULL, lease TEXT NOT NULL, participant TEXT NOT NULL, task_id TEXT NULL,
        hook_family TEXT NULL, kind TEXT NOT NULL DEFAULT 'session', ref TEXT NOT NULL DEFAULT '',
        attached_at REAL NOT NULL, last_seen_at REAL NOT NULL, waiting_until REAL NULL,
        PRIMARY KEY(project_id, view));
      -- Phase 3: check findings. One run replaces a board's whole set; a person's override is by board and content hash; the ledger says which content a board's findings were made for.
      CREATE TABLE IF NOT EXISTS canvas_findings(
        seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL, project_id TEXT NOT NULL, view TEXT NOT NULL, board TEXT NOT NULL, hash TEXT NOT NULL,
        plugin TEXT NOT NULL, rule TEXT NOT NULL, severity TEXT NOT NULL, message TEXT NOT NULL, selector TEXT NULL, viewport TEXT NULL, theme TEXT NULL);
      CREATE INDEX IF NOT EXISTS canvas_findings_board ON canvas_findings(project_id, view, board);
      CREATE TABLE IF NOT EXISTS canvas_finding_overrides(
        project_id TEXT NOT NULL, view TEXT NOT NULL, board TEXT NOT NULL, key TEXT NOT NULL, at REAL NOT NULL, PRIMARY KEY(project_id, view, board, key));
      CREATE TABLE IF NOT EXISTS canvas_check_kinds(
        project_id TEXT NOT NULL, kind TEXT NOT NULL, PRIMARY KEY(project_id, kind));
      CREATE TABLE IF NOT EXISTS canvas_check_projects(
        project_id TEXT PRIMARY KEY, applies INTEGER NOT NULL);
      -- Phase 5: the latest comparison of a built screen with a board (one per board and view): what was compared and the result as the plugin gave it.
      CREATE TABLE IF NOT EXISTS canvas_verify(
        project_id TEXT NOT NULL, view TEXT NOT NULL, board TEXT NOT NULL, hash TEXT NOT NULL, matched INTEGER NOT NULL, mismatches INTEGER NOT NULL,
        result TEXT NOT NULL, at REAL NOT NULL, PRIMARY KEY(project_id, view, board));
      CREATE TABLE IF NOT EXISTS canvas_checks(
        project_id TEXT NOT NULL, view TEXT NOT NULL, board TEXT NOT NULL, key TEXT NOT NULL, signature TEXT NOT NULL, hash TEXT NOT NULL, at REAL NOT NULL,
        PRIMARY KEY(project_id, view, board));
    `);
    const buildColumns = db.query<{ name: string }, []>("PRAGMA table_info(canvas_build_boards)").all();
    const addSourceView = !buildColumns.some(c => c.name === "source_view");
    if (addSourceView) db.exec("ALTER TABLE canvas_build_boards ADD COLUMN source_view TEXT");
    if (backfillBuilds) db.exec(`INSERT INTO canvas_build_boards(run_id, project_id, board, hash, at)
      SELECT run_id, project_id, board, hash, at FROM canvas_builds`);
    // Earlier builds did not record their source view. Recover an unambiguous run approval
    // that existed at handoff only when the base board had no matching approval.
    if (backfillBuilds || addSourceView) db.exec(`
      UPDATE canvas_build_boards AS b SET source_view = (
        SELECT min(a.view) FROM canvas_run_approvals a
        WHERE a.project_id = b.project_id AND a.board = b.board AND a.hash = b.hash AND a.at <= b.at
        HAVING count(*) = 1)
      WHERE NOT EXISTS (SELECT 1 FROM canvas_approvals a
        WHERE a.project_id = b.project_id AND a.board = b.board AND a.hash = b.hash AND a.at <= b.at)`);
    const columns = db.query<{ name: string }, []>("PRAGMA table_info(canvas_projects)").all().map(c => c.name);
    if (!columns.includes("index_hash")) db.exec("ALTER TABLE canvas_projects ADD COLUMN index_hash TEXT NULL");
    if (!columns.includes("common_dir")) db.exec("ALTER TABLE canvas_projects ADD COLUMN common_dir TEXT NULL");
    if (!columns.includes("send_mode")) db.exec("ALTER TABLE canvas_projects ADD COLUMN send_mode TEXT NULL");
    const viewColumns = db.query<{ name: string }, []>("PRAGMA table_info(canvas_views)").all().map(c => c.name);
    if (!viewColumns.includes("index_error")) db.exec("ALTER TABLE canvas_views ADD COLUMN index_error TEXT NULL");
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
  common_dir: string | null; send_mode: string | null;
};
const toProject = (r: RawProject): ProjectRow => ({
  id: r.id, root: r.root, repo: r.repo, relPath: r.rel_path, name: r.name,
  token: r.token ?? "", rev: r.rev, openedAt: r.opened_at, indexError: r.index_error,
  indexHash: r.index_hash ?? null, commonDir: r.common_dir ?? null,
  sendMode: r.send_mode === "immediate" ? "immediate" : "batch",
});

export function getProject(ctx: Ctx, id: string): ProjectRow | null {
  const r = canvasDatabase(ctx).query<RawProject, [string]>("SELECT * FROM canvas_projects WHERE id = ?").get(id);
  return r ? toProject(r) : null;
}

export function listProjects(ctx: Ctx): ProjectRow[] {
  return canvasDatabase(ctx).query<RawProject, []>("SELECT * FROM canvas_projects WHERE token IS NOT NULL ORDER BY opened_at, id").all().map(toProject);
}

export interface OpenInput {
  /** The base view's folder (main checkout's copy when it exists, else the opened folder). */
  root: string; repo: string | null; relPath: string | null; name: string;
  /** The repository's shared git directory; with relPath it is the project's identity. */
  commonDir?: string | null;
}

/**
 * Idempotent on the project's identity: (commonDir, relPath) in git, else root. A row opened
 * before the identity was recorded is found by its root and adopted. A closed project keeps
 * its id and gets a fresh token.
 */
export function openProject(ctx: Ctx, input: OpenInput): ProjectRow {
  const db = canvasDatabase(ctx);
  const commonDir = input.commonDir ?? null;
  return db.transaction((): ProjectRow => {
    let existing = commonDir !== null && input.relPath !== null
      ? db.query<RawProject, [string, string]>("SELECT * FROM canvas_projects WHERE common_dir = ? AND rel_path = ? ORDER BY opened_at, id LIMIT 1").get(commonDir, input.relPath)
      : null;
    existing ??= db.query<RawProject, [string]>("SELECT * FROM canvas_projects WHERE root = ?").get(input.root);
    if (existing && commonDir !== null && existing.common_dir === null) {
      db.query("UPDATE canvas_projects SET common_dir = ?, rel_path = ? WHERE id = ?").run(commonDir, input.relPath, existing.id);
    }
    if (existing?.token) return toProject(db.query<RawProject, [string]>("SELECT * FROM canvas_projects WHERE id = ?").get(existing.id)!);
    if (existing) {
      db.query("UPDATE canvas_projects SET token = ?, repo = ?, rel_path = ?, name = ?, opened_at = ? WHERE id = ?")
        .run(newToken(), input.repo, input.relPath, input.name, Date.now(), existing.id);
      return toProject(db.query<RawProject, [string]>("SELECT * FROM canvas_projects WHERE id = ?").get(existing.id)!);
    }
    const id = newProjectId();
    db.query("INSERT INTO canvas_projects(id, root, repo, rel_path, name, token, rev, opened_at, index_error, common_dir) VALUES(?,?,?,?,?,?,0,?,NULL,?)")
      .run(id, input.root, input.repo, input.relPath, input.name, newToken(), Date.now(), commonDir);
    return toProject(db.query<RawProject, [string]>("SELECT * FROM canvas_projects WHERE id = ?").get(id)!);
  }).immediate();
}

/** Records that `runId` was started for this project (canvas.kind.start). */
export function linkRunProject(ctx: Ctx, projectId: string, runId: string): void {
  canvasDatabase(ctx).query("INSERT OR IGNORE INTO canvas_run_projects(project_id, run_id, at) VALUES(?,?,?)").run(projectId, runId, ctx.now);
}

/** The projects a run is linked to. */
export function projectsOfRun(ctx: Ctx, runId: string): string[] {
  return canvasDatabase(ctx).query<{ project_id: string }, [string]>("SELECT project_id FROM canvas_run_projects WHERE run_id = ? ORDER BY project_id").all(runId).map(r => r.project_id);
}

/** Whether a run is linked to a canvas project (canvas.kind.start, or the person's approval at its review). */
export function runHasProject(ctx: Ctx, runId: string): boolean {
  return !!canvasDatabase(ctx).query("SELECT 1 FROM canvas_run_projects WHERE run_id = ? LIMIT 1").get(runId);
}

/** The runs started for this project, newest first. */
export function runsOfProject(ctx: Ctx, projectId: string): string[] {
  return canvasDatabase(ctx).query<{ run_id: string }, [string]>("SELECT run_id FROM canvas_run_projects WHERE project_id = ? ORDER BY at DESC, run_id").all(projectId).map(r => r.run_id);
}

/** Whether the base view ever had content: a remembered index or a recorded revision. A base folder that never did is not created yet, not missing. */
export function baseEverSeen(ctx: Ctx, projectId: string): boolean {
  const db = canvasDatabase(ctx);
  return !!db.query("SELECT 1 FROM canvas_view_index WHERE project_id = ? AND view = 'base'").get(projectId)
    || !!db.query("SELECT 1 FROM canvas_revisions WHERE project_id = ? AND view = 'base' LIMIT 1").get(projectId);
}

/** Moves the base view to another folder (the main checkout's copy appeared). False when another row holds that root. */
export function setProjectRoot(ctx: Ctx, id: string, root: string, repo: string | null): boolean {
  try {
    canvasDatabase(ctx).query("UPDATE canvas_projects SET root = ?, repo = ? WHERE id = ?").run(root, repo, id);
    return true;
  } catch {
    return false; // UNIQUE(root): an older row for that folder exists; the project keeps its base.
  }
}

/** Records a folder of the project in another checkout. Names are unique per project (a suffix is added). */
export function addCheckout(ctx: Ctx, projectId: string, root: string, name: string): void {
  const db = canvasDatabase(ctx);
  db.transaction(() => {
    if (db.query("SELECT 1 FROM canvas_checkouts WHERE project_id = ? AND root = ?").get(projectId, root)) return;
    const taken = new Set(db.query<{ name: string }, [string]>("SELECT name FROM canvas_checkouts WHERE project_id = ?").all(projectId).map(r => r.name));
    let unique = name;
    for (let n = 2; taken.has(unique); n++) unique = `${name.slice(0, 28)}-${n}`;
    db.query("INSERT INTO canvas_checkouts(project_id, root, name) VALUES(?,?,?)").run(projectId, root, unique);
  }).immediate();
}

export function listCheckouts(ctx: Ctx, projectId: string): CheckoutRow[] {
  return canvasDatabase(ctx).query<{ project_id: string; root: string; name: string }, [string]>(
    "SELECT * FROM canvas_checkouts WHERE project_id = ? ORDER BY name").all(projectId)
    .map(r => ({ projectId: r.project_id, root: r.root, name: r.name }));
}

export function removeCheckout(ctx: Ctx, projectId: string, root: string): void {
  canvasDatabase(ctx).query("DELETE FROM canvas_checkouts WHERE project_id = ? AND root = ?").run(projectId, root);
}

/**
 * The person's approval of a board's content (ADR 0033 decision 8). Written only by the
 * human-gated `canvas.board.set`; a board counts as approved only while its content hash
 * still matches the recorded one.
 */
export function recordApproval(ctx: Ctx, projectId: string, board: string, hash: string): void {
  canvasDatabase(ctx).query(
    `INSERT INTO canvas_approvals(project_id, board, hash, at) VALUES(?,?,?,?)
     ON CONFLICT(project_id, board) DO UPDATE SET hash = excluded.hash, at = excluded.at`,
  ).run(projectId, board, hash, Date.now());
}

export function clearApproval(ctx: Ctx, projectId: string, board: string): void {
  canvasDatabase(ctx).query("DELETE FROM canvas_approvals WHERE project_id = ? AND board = ?").run(projectId, board);
}

/** Records the person's approval, at a design run's review, of a board's content on that run's copy (`view` is the run's view). */
export function recordRunApproval(ctx: Ctx, projectId: string, view: string, board: string, hash: string): void {
  canvasDatabase(ctx).query(
    `INSERT INTO canvas_run_approvals(project_id, view, board, hash, at) VALUES(?,?,?,?,?)
     ON CONFLICT(project_id, view, board) DO UPDATE SET hash = excluded.hash, at = excluded.at`,
  ).run(projectId, view, board, hash, Date.now());
}

/** The approvals of a design run's copy: approved content hash by board id. */
export function listRunApprovals(ctx: Ctx, projectId: string, view: string): Map<string, string> {
  return new Map(canvasDatabase(ctx).query<{ board: string; hash: string }, [string, string]>(
    "SELECT board, hash FROM canvas_run_approvals WHERE project_id = ? AND view = ?").all(projectId, view).map(r => [r.board, r.hash]));
}

/** Approved content hash by board id. */
export function listApprovals(ctx: Ctx, projectId: string): Map<string, string> {
  return new Map(canvasDatabase(ctx).query<{ board: string; hash: string }, [string]>(
    "SELECT board, hash FROM canvas_approvals WHERE project_id = ?").all(projectId).map(r => [r.board, r.hash]));
}

/** The latest build run started for a board (base view), and the content it was started for. */
export interface BuildRow { board: string; runId: string; hash: string; at: number }
export function recordBuild(ctx: Ctx, projectId: string, board: string, runId: string, hash: string, sourceView = "base"): void {
  const db = canvasDatabase(ctx);
  const at = Date.now();
  db.transaction(() => {
    db.query("INSERT INTO canvas_build_boards(run_id, project_id, board, hash, at, source_view) VALUES(?,?,?,?,?,?)")
      .run(runId, projectId, board, hash, at, sourceView);
    db.query(
      `INSERT INTO canvas_builds(project_id, board, run_id, hash, at) VALUES(?,?,?,?,?)
       ON CONFLICT(project_id, board) DO UPDATE SET run_id = excluded.run_id, hash = excluded.hash, at = excluded.at`,
    ).run(projectId, board, runId, hash, at);
  }).immediate();
}
/** Whether a run was started by a build of a canvas project's boards (canvas.kind.build), for any project. */
export function isBuildRun(ctx: Ctx, runId: string): boolean {
  return buildsOfRun(ctx, runId).length > 0;
}

/** Each handed-off board of the nearest canvas build in the run's ancestry. */
export function buildsOfRun(ctx: Ctx, runId: string): (BuildRow & { projectId: string; sourceView: string | null; mismatches: number | null })[] {
  const db = canvasDatabase(ctx);
  const seen = new Set<string>();
  for (let id: string | undefined = runId; id && !seen.has(id); id = getRun(ctx, id)?.parentRunId) {
    const rows = db.query<BuildRow & { projectId: string; sourceView: string | null; mismatches: number | null }, [string]>(
      "SELECT project_id AS projectId, board, run_id AS runId, hash, at, source_view AS sourceView, mismatches FROM canvas_build_boards WHERE run_id = ? ORDER BY project_id, board").all(id);
    if (rows.length) return rows;
    seen.add(id);
  }
  return [];
}

export function listBuilds(ctx: Ctx, projectId: string): BuildRow[] {
  const db = canvasDatabase(ctx);
  const latest = db.query<BuildRow, [string]>(
    "SELECT board, run_id AS runId, hash, at FROM canvas_builds WHERE project_id = ? ORDER BY board").all(projectId);
  if (!latest.length || !workflowSchemaPresent(ctx)) return latest;
  // A newer build may concern a different revision. Keep the previous running revision discoverable after a reload.
  const others = db.query<BuildRow, [string]>(
    `SELECT b.board, b.run_id AS runId, b.hash, b.at FROM canvas_build_boards b
     JOIN workflow_runs r ON r.id = b.run_id AND r.status IN ('running','waiting')
     JOIN canvas_builds latest ON latest.project_id = b.project_id AND latest.board = b.board
     WHERE b.project_id = ? AND b.run_id != latest.run_id ORDER BY b.board, b.at DESC`).all(projectId);
  return [...latest, ...others];
}

/** Remembers a view's last good canvas.json (written only when it changes), so a malformed or missing
 *  index keeps its boards listed and servable, also across restarts. */
export function saveViewIndex(ctx: Ctx, projectId: string, view: string, index: CanvasIndex): void {
  const db = canvasDatabase(ctx);
  const json = JSON.stringify(index);
  const cur = db.query<{ files: string }, [string, string]>("SELECT files FROM canvas_view_index WHERE project_id = ? AND view = ?").get(projectId, view);
  if (cur?.files === json) return;
  db.query(`INSERT INTO canvas_view_index(project_id, view, files) VALUES(?,?,?)
    ON CONFLICT(project_id, view) DO UPDATE SET files = excluded.files`).run(projectId, view, json);
}

/** A view's last good canvas.json, or null when none was ever read. */
export function viewIndex(ctx: Ctx, projectId: string, view: string): CanvasIndex | null {
  const row = canvasDatabase(ctx).query<{ files: string }, [string, string]>("SELECT files FROM canvas_view_index WHERE project_id = ? AND view = ?").get(projectId, view);
  if (!row) return null;
  const parsed = parseIndex(row.files);
  return parsed.ok ? parsed.index : null;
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

/** Whether comments are sent as they are written. Does not move the revision, which tracks the canvas index. */
export function setSendMode(ctx: Ctx, id: string, mode: SendMode): void {
  canvasDatabase(ctx).query("UPDATE canvas_projects SET send_mode = ? WHERE id = ?").run(mode, id);
}

/** Records the index hash without moving the revision. */
export function setIndexHash(ctx: Ctx, id: string, hash: string | null): void {
  canvasDatabase(ctx).query("UPDATE canvas_projects SET index_hash = ? WHERE id = ?").run(hash, id);
}

export function upsertView(ctx: Ctx, row: ViewRow): void {
  canvasDatabase(ctx).query(
    `INSERT INTO canvas_views(project_id, view, root, task_id, state, index_error) VALUES(?,?,?,?,?,?)
     ON CONFLICT(project_id, view) DO UPDATE SET root = excluded.root, task_id = excluded.task_id, state = excluded.state, index_error = excluded.index_error`,
  ).run(row.projectId, row.view, row.root, row.taskId, row.state, row.indexError ?? null);
}

export function listViews(ctx: Ctx, projectId: string): ViewRow[] {
  return canvasDatabase(ctx)
    .query<{ project_id: string; view: string; root: string; task_id: string | null; state: "ok" | "missing"; index_error: string | null }, [string]>(
      "SELECT * FROM canvas_views WHERE project_id = ? ORDER BY view")
    .all(projectId)
    .map(r => ({ projectId: r.project_id, view: r.view, root: r.root, taskId: r.task_id, state: r.state, indexError: r.index_error ?? null }));
}

const blobDir = (ctx: Ctx, hash: string): string => join(ctx.pacerHome, "canvas", "blobs", hash.slice(0, 2));

const sha256Hex = (bytes: Uint8Array): string => createHash("sha256").update(bytes).digest("hex");

/** The blob's bytes when its content matches its name; null when absent, unreadable or torn. */
function verifiedBlob(path: string, hash: string): Uint8Array | null {
  try {
    const bytes = new Uint8Array(readFileSync(path));
    return sha256Hex(bytes) === hash ? bytes : null;
  } catch {
    return null;
  }
}

/** Writes a content-addressed blob durably: temp file, fsync, rename, directory fsync. An existing blob is kept only if it verifies. */
function writeBlob(ctx: Ctx, hash: string, bytes: Uint8Array): void {
  const dir = blobDir(ctx, hash);
  const dest = join(dir, hash);
  if (verifiedBlob(dest, hash)) return;
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  const tmp = join(dir, `${hash}.tmp-${process.pid}-${randomBytes(4).toString("hex")}`);
  const fd = openSync(tmp, constants.O_WRONLY | constants.O_CREAT | constants.O_EXCL, 0o600);
  try {
    let off = 0;
    while (off < bytes.length) off += writeSync(fd, bytes, off, bytes.length - off);
    fsyncSync(fd);
  } catch (e) {
    try { closeSync(fd); } catch { /* already closed */ }
    try { unlinkSync(tmp); } catch { /* the write error is the one to report */ }
    throw e;
  }
  closeSync(fd);
  try {
    renameSync(tmp, dest);
  } catch (e) {
    try { unlinkSync(tmp); } catch { /* the rename error is the one to report */ }
    throw e;
  }
  const dfd = openSync(dir, "r");
  try { fsyncSync(dfd); } finally { closeSync(dfd); }
}

/** Appends a revision unless the latest one for (project, view, file) has the same hash. */
export function recordRevision(ctx: Ctx, row: RevisionRow, bytes: Uint8Array): boolean {
  if (!HASH.test(row.hash) || sha256Hex(bytes) !== row.hash) {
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

/** A recorded revision's bytes, verified against its hash; null when missing or torn. */
export function readBlob(ctx: Ctx, hash: string): Uint8Array | null {
  if (!HASH.test(hash)) return null;
  return verifiedBlob(join(blobDir(ctx, hash), hash), hash);
}
