// Findings: what check plugins (and pacer itself, for a layout it could not verify) say about a board's current
// content. They live in the task store, shared by every thread, because the status a board is shown with depends on
// them (scan.ts) and that scan runs in the background worker as well as in the service's main thread. One check run
// replaces a board's whole set; a set belongs to one content hash and counts only while the board still has it.
import { createHash } from "node:crypto";
import type { Ctx } from "../types";
import { canvasDatabase } from "./store";
import { verifyResultSchema, type VerifyResult } from "./verify-schema";
import { line } from "./text";

export const FINDING_SEVERITIES = ["block", "warn", "info"] as const;
export type FindingSeverity = (typeof FINDING_SEVERITIES)[number];
export const FINDING_MESSAGE_MAX = 500;
export const FINDING_RULE_MAX = 128;
export const FINDING_SELECTOR_MAX = 1024;
/** The `plugin` of findings pacer itself raises. A plugin with this id is never asked to check (check.ts), so the name cannot be taken over. */
export const CORE_FINDING_SOURCE = "pacer";

export interface Finding {
  id: string; projectId: string; board: string; view: string;
  /** The board's content hash the finding was made for. */
  hash: string;
  plugin: string; rule: string; severity: FindingSeverity;
  /** Plain text, one line, at most 500 characters: the plugin's words are never markup. */
  message: string;
  selector?: string; viewport?: "phone" | "tablet" | "desktop"; theme?: "light" | "dark";
  /** Set on a blocking finding the person overrode for the board's current content (a view of the finding, never stored). */
  overridden?: true;
}

/**
 * One finding as a person reads it: a rule on an element that fires in both themes is one row that lists both
 * ("light, dark"). Every count a person sees ("3 blocking") counts rows, in the CLI and in the app; the stored findings
 * stay one per theme, which is what a plugin gave and what a stale-content check compares.
 */
export type FindingRow = Finding & { themes: ("light" | "dark")[] };
const THEME_ORDER = ["light", "dark"] as const;
/** The identity of a row: everything about a finding except its theme and id. */
export const rowKey = (f: Finding): string => JSON.stringify([f.view, f.board, f.plugin, f.rule, f.severity, f.message, f.selector ?? "", f.viewport ?? ""]);
/** Merges findings that differ only in theme; the first of each keeps its id, order is kept. */
export function groupFindings(list: readonly Finding[]): FindingRow[] {
  const rows = new Map<string, FindingRow>();
  for (const f of list) {
    const key = rowKey(f), row = rows.get(key);
    if (!row) rows.set(key, { ...f, themes: f.theme ? [f.theme] : [] });
    else {
      if (f.theme && !row.themes.includes(f.theme)) row.themes = THEME_ORDER.filter(t => t === f.theme || row.themes.includes(t));
      if (f.overridden) row.overridden = true;
    }
  }
  return [...rows.values()];
}

/** What a run decided for one finding, before it has an id. */
export type FindingDraft = Omit<Finding, "id" | "projectId" | "board" | "view" | "hash">;

/** Terminal escape sequences (CSI, OSC, 8-bit CSI): a plugin's colour codes are not words. */
const ESCAPES = /\u001b\[[0-?]*[ -/]*[@-~]|\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)?|\u009b[0-?]*[ -/]*[@-~]|\u001b./g;

/** Plugin text as one bounded plain line; `fallback` when nothing printable is left. */
export function plainText(text: string, max: number, fallback: string): string {
  return line(text.replace(ESCAPES, ""), max) || fallback;
}

/** Stable across runs for the same finding on the same board. A finding a plugin gives twice is one finding. */
export function withIds(projectId: string, view: string, board: string, hash: string, drafts: readonly FindingDraft[]): Finding[] {
  const seen = new Set<string>();
  const out: Finding[] = [];
  for (const d of drafts) {
    const base = JSON.stringify([projectId, view, board, d.plugin, d.rule, d.severity, d.message, d.selector ?? "", d.viewport ?? "", d.theme ?? ""]);
    if (seen.has(base)) continue;
    seen.add(base);
    out.push({ ...d, id: `fnd_${createHash("sha256").update(`${base}\0${0}`).digest("hex").slice(0, 12)}`, projectId, board, view, hash });
  }
  return out;
}

type Row = {
  id: string; project_id: string; view: string; board: string; hash: string; plugin: string; rule: string; severity: FindingSeverity;
  message: string; selector: string | null; viewport: Finding["viewport"] | null; theme: Finding["theme"] | null;
};
const toFinding = (r: Row): Finding => ({
  id: r.id, projectId: r.project_id, board: r.board, view: r.view, hash: r.hash, plugin: r.plugin, rule: r.rule, severity: r.severity, message: r.message,
  ...(r.selector === null ? {} : { selector: r.selector }), ...(r.viewport === null ? {} : { viewport: r.viewport }), ...(r.theme === null ? {} : { theme: r.theme }),
});

/** Every stored finding of a project, in the order the runs gave them. */
export function storedFindings(ctx: Ctx, projectId: string, where: { view?: string; board?: string } = {}): Finding[] {
  const rows = canvasDatabase(ctx).query<Row, [string]>("SELECT * FROM canvas_findings WHERE project_id = ? ORDER BY seq").all(projectId);
  return rows.map(toFinding).filter(f => (where.view === undefined || f.view === where.view) && (where.board === undefined || f.board === where.board));
}

/** Replaces a board's findings; returns whether the stored set changed. */
export function replaceFindings(ctx: Ctx, projectId: string, view: string, board: string, found: readonly Finding[]): boolean {
  const db = canvasDatabase(ctx);
  return db.transaction((): boolean => {
    const before = db.query<Row, [string, string, string]>("SELECT * FROM canvas_findings WHERE project_id = ? AND view = ? AND board = ? ORDER BY seq").all(projectId, view, board).map(toFinding);
    const same = (list: readonly Finding[]) => JSON.stringify(list.map(f => [f.id, f.hash, f.plugin, f.rule, f.severity, f.message, f.selector ?? null, f.viewport ?? null, f.theme ?? null]));
    if (same(before) === same(found)) return false;
    db.query("DELETE FROM canvas_findings WHERE project_id = ? AND view = ? AND board = ?").run(projectId, view, board);
    const insert = db.query("INSERT INTO canvas_findings(id, project_id, view, board, hash, plugin, rule, severity, message, selector, viewport, theme) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)");
    for (const f of found) insert.run(f.id, projectId, view, board, f.hash, f.plugin, f.rule, f.severity, f.message, f.selector ?? null, f.viewport ?? null, f.theme ?? null);
    return true;
  }).immediate();
}

/**
 * Drops the findings, check record and override of one board in one view; of a board in every view when no view is
 * given; or of a whole project. A board can be gone from one view (a task's copy was accepted or put back) while the
 * base board stays, so the caller names the view it lost. `keepOverrides` leaves the person's overrides: they are bound
 * to content, so they hold again if the same content is checked later (the kind was turned off and on). Returns the boards that had findings.
 */
export function forgetFindings(ctx: Ctx, projectId: string, board?: string, view?: string, o: { keepOverrides?: boolean } = {}): { view: string; board: string }[] {
  const db = canvasDatabase(ctx);
  return db.transaction(() => {
    const had = db.query<{ view: string; board: string }, [string]>("SELECT DISTINCT view, board FROM canvas_findings WHERE project_id = ?").all(projectId)
      .filter(r => (board === undefined || r.board === board) && (view === undefined || r.view === view));
    const where = ["project_id = ?", ...(board === undefined ? [] : ["board = ?"]), ...(view === undefined ? [] : ["view = ?"])].join(" AND ");
    const args = [projectId, ...(board === undefined ? [] : [board]), ...(view === undefined ? [] : [view])];
    for (const table of o.keepOverrides ? ["canvas_findings", "canvas_checks", "canvas_verify"] : ["canvas_findings", "canvas_checks", "canvas_finding_overrides", "canvas_verify"]) db.query(`DELETE FROM ${table} WHERE ${where}`).run(...args);
    return had;
  }).immediate();
}

/** Every view and board something is stored for: findings, a check record or an override. */
export function storedBoards(ctx: Ctx, projectId: string): { view: string; board: string }[] {
  return canvasDatabase(ctx).query<{ view: string; board: string }, [string, string, string, string]>(
    `SELECT view, board FROM canvas_findings WHERE project_id = ? UNION SELECT view, board FROM canvas_checks WHERE project_id = ?
     UNION SELECT view, board FROM canvas_finding_overrides WHERE project_id = ? UNION SELECT view, board FROM canvas_verify WHERE project_id = ?`).all(projectId, projectId, projectId, projectId);
}

/** What a run was made for: the content and everything else that decides the findings. A board is current while both match. */
export interface CheckRecord { key: string; signature: string; hash: string }
export function checkRecord(ctx: Ctx, projectId: string, view: string, board: string): CheckRecord | null {
  return canvasDatabase(ctx).query<CheckRecord, [string, string, string]>("SELECT key, signature, hash FROM canvas_checks WHERE project_id = ? AND view = ? AND board = ?").get(projectId, view, board);
}
export function recordCheck(ctx: Ctx, projectId: string, view: string, board: string, record: CheckRecord): void {
  canvasDatabase(ctx).query(
    `INSERT INTO canvas_checks(project_id, view, board, key, signature, hash, at) VALUES(?,?,?,?,?,?,?)
     ON CONFLICT(project_id, view, board) DO UPDATE SET key = excluded.key, signature = excluded.signature, hash = excluded.hash, at = excluded.at`,
  ).run(projectId, view, board, record.key, record.signature, record.hash, Date.now());
}

/**
 * The person's override of a board's blocking findings, for exactly this content in this view: `key` is the check's key
 * (content and shared files, report.ts), so a change to either ends it. Only a person writes one (ops-canvas.ts).
 */
export function recordOverride(ctx: Ctx, projectId: string, view: string, board: string, key: string): void {
  canvasDatabase(ctx).query(
    `INSERT INTO canvas_finding_overrides(project_id, view, board, key, at) VALUES(?,?,?,?,?)
     ON CONFLICT(project_id, view, board, key) DO UPDATE SET at = excluded.at`,
  ).run(projectId, view, board, key, Date.now());
}
export function isOverridden(ctx: Ctx, projectId: string, view: string, board: string, key: string): boolean {
  return canvasDatabase(ctx).query("SELECT 1 FROM canvas_finding_overrides WHERE project_id = ? AND view = ? AND board = ? AND key = ?").get(projectId, view, board, key) !== null;
}

/** Every check record of a project, by view and board. */
export function checkRecords(ctx: Ctx, projectId: string): Map<string, CheckRecord> {
  const rows = canvasDatabase(ctx).query<CheckRecord & { view: string; board: string }, [string]>("SELECT view, board, key, signature, hash FROM canvas_checks WHERE project_id = ?").all(projectId);
  return new Map(rows.map(r => [JSON.stringify([r.view, r.board]), r]));
}

/**
 * Every kind a project has named in its canvas.json (`""` for none), kept here and not in the project: an agent writes
 * that file, so changing or removing `kind` there must not take the checks away. Only a person's reset clears them.
 */
export function rememberKind(ctx: Ctx, projectId: string, kind: string): void {
  const db = canvasDatabase(ctx);
  // A plain read first: a scan that sees nothing new takes no write lock.
  if (db.query("SELECT 1 FROM canvas_check_kinds WHERE project_id = ? AND kind = ?").get(projectId, kind) === null)
    db.query("INSERT OR IGNORE INTO canvas_check_kinds(project_id, kind) VALUES(?,?)").run(projectId, kind);
}
export function rememberedKinds(ctx: Ctx, projectId: string): string[] {
  return canvasDatabase(ctx).query<{ kind: string }, [string]>("SELECT kind FROM canvas_check_kinds WHERE project_id = ? ORDER BY kind").all(projectId).map(r => r.kind);
}
export function forgetKinds(ctx: Ctx, projectId: string): void {
  canvasDatabase(ctx).query("DELETE FROM canvas_check_kinds WHERE project_id = ?").run(projectId);
}

/** Whether check plugins apply to the project, as the service last saw it: the scan (which cannot run plugins) shows `checking` meanwhile. */
export function setChecksApply(ctx: Ctx, projectId: string, applies: boolean): void {
  const db = canvasDatabase(ctx);
  // Read first: the canvas tables share the task database, and a write that changes nothing still looks like a task change.
  const now = db.query<{ applies: number }, [string]>("SELECT applies FROM canvas_check_projects WHERE project_id = ?").get(projectId)?.applies;
  if ((now ?? 0) === (applies ? 1 : 0)) return; // no row reads as `false`
  db.query("INSERT INTO canvas_check_projects(project_id, applies) VALUES(?,?) ON CONFLICT(project_id) DO UPDATE SET applies = excluded.applies").run(projectId, applies ? 1 : 0);
}

/**
 * What a scan needs to show a board's status: the blocking findings open for the board's current content, counted as rows (a finding in both themes is one; none once a
 * person overrode exactly this content), and whether the board waits for a check. Read once per scan; `keyOf` is the
 * report key of a board as it is now and is only asked for boards that were checked.
 */
export interface Gate {
  open(view: string, board: string, file: string, hash: string): number;
  /** The board was not checked for its content as it is now (and shared files), and a check is due. */
  unchecked(view: string, board: string, file: string, hash: string): boolean;
}
export function readGate(ctx: Ctx, projectId: string, keyOf: (view: string, file: string, hash: string) => string): Gate {
  const db = canvasDatabase(ctx);
  const applies = db.query<{ applies: number }, [string]>("SELECT applies FROM canvas_check_projects WHERE project_id = ?").get(projectId)?.applies === 1;
  const records = checkRecords(ctx, projectId);
  const key = (view: string, file: string, hash: string): string | null => { try { return keyOf(view, file, hash); } catch { return null; } };
  const unchecked: Gate["unchecked"] = (view, board, file, hash) => {
    const record = records.get(JSON.stringify([view, board]));
    if (!record) return applies;
    return record.key !== key(view, file, hash);
  };
  const blocks = new Map<string, number>();
  for (const r of db.query<{ view: string; board: string; hash: string; n: number }, [string]>(
    "SELECT view, board, hash, COUNT(DISTINCT json_array(plugin, rule, message, COALESCE(selector, ''), COALESCE(viewport, ''))) AS n FROM canvas_findings WHERE project_id = ? AND severity = 'block' GROUP BY view, board, hash").all(projectId))
    blocks.set(JSON.stringify([r.view, r.board, r.hash]), r.n);
  if (!blocks.size) return { open: () => 0, unchecked };
  const overridden = new Set(db.query<{ view: string; board: string; key: string }, [string]>("SELECT view, board, key FROM canvas_finding_overrides WHERE project_id = ?").all(projectId).map(r => JSON.stringify([r.view, r.board, r.key])));
  return {
    open: (view, board, file, hash) => {
      const n = blocks.get(JSON.stringify([view, board, hash])) ?? 0;
      if (!n) return 0;
      const record = records.get(JSON.stringify([view, board])), k = record ? key(view, file, hash) : null;
      return k !== null && record?.key === k && overridden.has(JSON.stringify([view, board, k])) ? 0 : n;
    },
    unchecked,
  };
}

// ---- Verification: a built screen compared with a board (phase 5) ----

/** What the canvas shows of a board's latest comparison: `stale` is true once the board is not the content it was compared with. */
export interface VerifySummary { matched: number; mismatches: number; at: number; stale: boolean }

/** Keeps the latest comparison of a board in a view, replacing the one before. The time is pacer's, not the plugin's. */
export function recordVerify(ctx: Ctx, projectId: string, view: string, board: string, result: VerifyResult): VerifyResult {
  const stored = { ...result, board, at: Date.now() };
  canvasDatabase(ctx).query(
    `INSERT INTO canvas_verify(project_id, view, board, hash, matched, mismatches, result, at) VALUES(?,?,?,?,?,?,?,?)
     ON CONFLICT(project_id, view, board) DO UPDATE SET hash = excluded.hash, matched = excluded.matched, mismatches = excluded.mismatches, result = excluded.result, at = excluded.at`,
  ).run(projectId, view, board, stored.hash, stored.matched, stored.mismatches.length, JSON.stringify(stored), stored.at);
  return stored;
}

/** The latest comparison of a board in a view, or null. */
export function storedVerify(ctx: Ctx, projectId: string, view: string, board: string): VerifyResult | null {
  const row = canvasDatabase(ctx).query<{ result: string }, [string, string, string]>("SELECT result FROM canvas_verify WHERE project_id = ? AND view = ? AND board = ?").get(projectId, view, board);
  if (!row) return null;
  const parsed = verifyResultSchema.safeParse(JSON.parse(row.result));
  return parsed.success ? parsed.data : null;
}

/** Every board's latest comparison of a project, by view and board: the hash it was made for and its counts. Read once per scan. */
export function verifySummaries(ctx: Ctx, projectId: string): Map<string, { hash: string; matched: number; mismatches: number; at: number }> {
  const rows = canvasDatabase(ctx).query<{ view: string; board: string; hash: string; matched: number; mismatches: number; at: number }, [string]>(
    "SELECT view, board, hash, matched, mismatches, at FROM canvas_verify WHERE project_id = ?").all(projectId);
  return new Map(rows.map(r => [JSON.stringify([r.view, r.board]), { hash: r.hash, matched: r.matched, mismatches: r.mismatches, at: r.at }]));
}
