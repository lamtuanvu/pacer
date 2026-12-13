/**
 * Task-store seeding for the live harness and perf scripts, with no dependency on the TypeScript service.
 *
 * Choice: write the records the Rust service imports and reads, directly. The Rust store keeps a task as
 * one row of `state/tasks.db` (same DDL as `crates/store/src/task.rs`) and, for an older writer, a JSON copy
 * `tasks/<id>.json`; its first open of a home whose database has `user_version` 0 imports any JSON copy by
 * revision (`crates/store/src/json_import.rs`), and a seeded row at the same revision is a no-op there. So a
 * home seeded here, before or while the binary runs, is read as ordinary state. We write both the row and the
 * JSON copy exactly as `createTask`/`updateTask` of the former TypeScript store did, so the results are
 * indistinguishable from it. The Rust CLI has no verb that creates a task without dispatching an executor,
 * which these fixtures must never do, so the CLI is not an option here.
 *
 * Differences from the former store, deliberate: no per-task file lock (a fixture writer is the only writer
 * while it runs; the SQLite immediate transaction still orders concurrent writers), no `machineId` stamp,
 * and a connection per call instead of a cached one.
 */
import { Database, type SQLQueryBindings } from "bun:sqlite";
import { randomBytes, randomUUID } from "node:crypto";
import { chmodSync, closeSync, existsSync, mkdirSync, openSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { assertNotRealInstall } from "./real-install-guard";

/** The slice of a service context these helpers use; callers may pass a wider object. */
export interface SeedCtx { home: string; pacerHome: string; now: number; [key: string]: unknown }

/** A task record. Loosely typed on purpose: the schema belongs to the Rust store, which validates it on read. */
export interface SeedTask {
  id: string; rev: number; state: string; createdAt: number;
  brief: { repo: string; [key: string]: unknown };
  attempts: Array<Record<string, unknown>>;
  kind: string | null; requestedExecutor: string | null; timeoutS: number;
  settledAt?: number; archived?: boolean; review?: { at?: number; [key: string]: unknown } | undefined;
  attemptStartedAt?: number; reviewRequest?: { at?: number; [key: string]: unknown } | undefined;
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  [key: string]: any;
}

export interface CreateTaskInput {
  title?: string; brief: SeedTask["brief"]; kind: string | null; requestedExecutor: string | null; timeoutS: number;
  [key: string]: unknown;
}

const TERMINAL_STATES = ["done", "partial", "failed", "limit", "stopped", "needs_input"];
const ID_RE = /^t-\d{8}-\d{6}-[0-9a-f]{4}$/;
const COLUMNS = "id, rev, state, created_at, updated_at, settled_at, repo, record, archived";
const PLACEHOLDERS = "?, ?, ?, ?, ?, ?, ?, ?, ?";
const BUSY_MS = 5000;

export const isTaskId = (id: string): boolean => ID_RE.test(id);
export const tasksDir = (ctx: SeedCtx): string => join(ctx.pacerHome, "tasks");

export function newTaskId(nowS: number): string {
  const d = new Date(nowS * 1000);
  const p = (n: number) => String(n).padStart(2, "0");
  const stamp = `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`;
  return `t-${stamp}-${randomBytes(2).toString("hex")}`;
}

/** Same DDL as `TaskStore::open_with` (crates/store/src/task.rs): tables, change log and its triggers. */
const SCHEMA = `
CREATE TABLE IF NOT EXISTS tasks (id TEXT PRIMARY KEY, rev INTEGER, state TEXT, created_at REAL, updated_at REAL, settled_at REAL NULL, repo TEXT NULL, record TEXT NOT NULL, json_mtime REAL, archived INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS tasks_state ON tasks(state);
CREATE INDEX IF NOT EXISTS tasks_updated_at ON tasks(updated_at);
CREATE INDEX IF NOT EXISTS tasks_created_at ON tasks(created_at);
CREATE INDEX IF NOT EXISTS tasks_retention ON tasks(archived, settled_at);
CREATE TABLE IF NOT EXISTS task_first_settle(task_id TEXT PRIMARY KEY, at REAL NOT NULL);
CREATE TABLE IF NOT EXISTS task_changes(seq INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT NOT NULL, rev INTEGER NOT NULL, state TEXT NOT NULL, at REAL NOT NULL);
CREATE INDEX IF NOT EXISTS task_changes_at ON task_changes(at);
CREATE TRIGGER IF NOT EXISTS task_changes_insert AFTER INSERT ON tasks BEGIN
  INSERT INTO task_changes(task_id,rev,state,at) VALUES(NEW.id,COALESCE(NEW.rev,0),COALESCE(NEW.state,''),COALESCE(NEW.updated_at,NEW.created_at,0)); END;
CREATE TRIGGER IF NOT EXISTS task_changes_update AFTER UPDATE ON tasks
  WHEN NEW.rev IS NOT OLD.rev OR NEW.state IS NOT OLD.state OR NEW.archived IS NOT OLD.archived BEGIN
  INSERT INTO task_changes(task_id,rev,state,at) VALUES(NEW.id,COALESCE(NEW.rev,0),COALESCE(NEW.state,''),COALESCE(NEW.updated_at,NEW.created_at,0)); END;`;

/**
 * Open (creating it privately) `<pacerHome>/state/tasks.db` with the task schema. The dispatch tables are
 * added by `./work-seed.ts` when a script needs work nodes or usage rows. The caller closes the handle.
 */
export function openSeedDb(ctx: SeedCtx): Database {
  // Every seed write goes through here: an unset PACER_HOME falling back to ~/.pacer must never be seeded.
  assertNotRealInstall(ctx.pacerHome, "seed the task store");
  const stateDir = resolve(ctx.pacerHome, "state");
  mkdirSync(stateDir, { recursive: true, mode: 0o700 });
  chmodSync(stateDir, 0o700);
  mkdirSync(tasksDir(ctx), { recursive: true, mode: 0o700 });
  const path = join(stateDir, "tasks.db");
  closeSync(openSync(path, "a", 0o600));
  chmodSync(path, 0o600);
  const db = new Database(path, { strict: true });
  try {
    db.run(`PRAGMA busy_timeout = ${BUSY_MS}`);
    db.run("PRAGMA journal_mode = WAL");
    db.run("PRAGMA synchronous = NORMAL");
    db.transaction(() => db.exec(SCHEMA)).immediate();
    // A home Rust already imported (marker present) must not be refused after a reseed that recreated tasks.db:
    // `TaskStore::refresh` rejects a database with user_version 0 while state/json-import.json exists. Version 1
    // is the value the Rust import sets (`SCHEMA_VERSION`). Without a marker the version stays 0 so Rust imports.
    if (existsSync(join(stateDir, "json-import.json"))) {
      const current = db.query<{ user_version: number }, []>("PRAGMA user_version").get()?.user_version ?? 0;
      if (current === 0) db.run("PRAGMA user_version = 1");
    }
  } catch (error) { db.close(); throw error; }
  return db;
}

const finite = (value: unknown): number => typeof value === "number" && Number.isFinite(value) ? value : 0;
const activityAt = (task: SeedTask): number => Math.max(task.createdAt, finite(task.attemptStartedAt), finite(task.review?.at), finite(task.reviewRequest?.at),
  ...task.attempts.map(a => finite(a.startedAt)), ...task.attempts.map(a => finite(a.endedAt)));
function settledAtOf(task: SeedTask): number {
  const times = [task.settledAt, task.review?.at, ...task.attempts.map(a => a.endedAt as number | undefined)].filter((n): n is number => typeof n === "number" && Number.isFinite(n));
  return times.length ? Math.max(task.createdAt, ...times) : Infinity;
}
function rowValues(task: SeedTask, now: number): SQLQueryBindings[] {
  const updated = Math.max(now, activityAt(task));
  return [task.id, task.rev, task.state, task.createdAt, updated,
    TERMINAL_STATES.includes(task.state) && Number.isFinite(settledAtOf(task)) ? settledAtOf(task) : null,
    task.brief.repo ?? null, JSON.stringify(task), task.archived ? 1 : 0];
}

function writeCompatibilityJson(ctx: SeedCtx, task: SeedTask): number {
  const file = join(tasksDir(ctx), `${task.id}.json`);
  const tmp = `${file}.${process.pid}.${randomUUID()}.tmp`;
  try {
    writeFileSync(tmp, JSON.stringify(task), { flag: "wx", mode: 0o600 });
    renameSync(tmp, file);
  } finally { rmSync(tmp, { force: true }); }
  return statSync(file).mtimeMs;
}

/** Create a queued task: the database row and its JSON copy, in one transaction. Same call shape and return as the former store. */
export function createTask(ctx: SeedCtx, input: CreateTaskInput): SeedTask {
  const db = openSeedDb(ctx);
  try {
    for (let i = 0; i < 65; i++) {
      const task = { rev: 1, id: newTaskId(ctx.now), createdAt: ctx.now, ...input, state: "queued", attempts: [] } as SeedTask;
      const created = db.transaction(() => {
        const result = db.query(`INSERT OR IGNORE INTO tasks (${COLUMNS}) VALUES (${PLACEHOLDERS})`).run(...rowValues(task, ctx.now));
        if (!result.changes) return false;
        db.query("UPDATE tasks SET json_mtime = ? WHERE id = ?").run(writeCompatibilityJson(ctx, task), task.id);
        return true;
      }).immediate();
      if (created) return task;
    }
    throw new Error("could not allocate a unique task id");
  } finally { db.close(); }
}

export function readTask(ctx: SeedCtx, id: string): SeedTask | null {
  if (!isTaskId(id)) return null;
  const db = openSeedDb(ctx);
  try {
    const row = db.query<{ record: string }, [string]>("SELECT record FROM tasks WHERE id = ?").get(id);
    if (!row) return null;
    const task = JSON.parse(row.record) as SeedTask;
    task.rev ??= 1;
    return task;
  } finally { db.close(); }
}

/** Read-modify-write one task (revision bump, JSON copy, settle bookkeeping) as the former store's `updateTask` did. */
export function updateTask(ctx: SeedCtx, id: string, mutate: (task: SeedTask) => void): SeedTask {
  const db = openSeedDb(ctx);
  try {
    return db.transaction(() => {
      const row = db.query<{ record: string }, [string]>("SELECT record FROM tasks WHERE id = ?").get(id);
      if (!row) throw new Error(`unknown task ${id}`);
      const t = JSON.parse(row.record) as SeedTask;
      t.rev ??= 1;
      const rev = t.rev, priorState = t.state, before = JSON.stringify(t);
      mutate(t);
      if (TERMINAL_STATES.includes(t.state) && !TERMINAL_STATES.includes(priorState)) t.settledAt = ctx.now;
      if (!TERMINAL_STATES.includes(t.state)) delete t.settledAt;
      t.id = id;
      if (JSON.stringify(t) === before) return t; // an update that changes nothing writes nothing
      t.rev = rev + 1;
      const mtime = writeCompatibilityJson(ctx, t);
      if (t.settledAt !== undefined) db.query("INSERT OR IGNORE INTO task_first_settle(task_id,at) VALUES(?,?)").run(id, t.settledAt);
      db.query("UPDATE tasks SET rev=?, state=?, created_at=?, updated_at=?, settled_at=?, repo=?, record=?, archived=?, json_mtime=? WHERE id=?")
        .run(...rowValues(t, Number.isFinite(ctx.now) ? ctx.now : Date.now() / 1000).slice(1), mtime, id);
      return t;
    }).immediate();
  } finally { db.close(); }
}
