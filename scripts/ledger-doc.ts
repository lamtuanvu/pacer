import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

/**
 * Generates the operation table of docs/testing/m2-ledger.md from
 * docs/testing/m2-ledger/<area>.json. Prose outside the BEGIN/END GENERATED
 * markers is never touched. Totals are not stored in the document (they would
 * make every status change conflict); `--totals` computes them on demand.
 */

export type LedgerStatus = "native" | "selective" | "forwarded";

export interface LedgerOperation {
  name: string;
  status: LedgerStatus;
  /** Owner slice: the slice or lane that owns the native handler (empty for forwarded). */
  slice?: string;
  reason: string;
  /** Route cell override, only when it cannot be derived from status and slice. */
  route?: string;
  /** A native operation that still reaches the core in one stated case; the gate lists it, never counts it. */
  exception?: string;
}

export interface LedgerArea {
  area: string;
  operations: LedgerOperation[];
}

const STATUSES: readonly LedgerStatus[] = ["native", "selective", "forwarded"];
const OPS_BEGIN = "<!-- BEGIN GENERATED: operations (bun run ledger:doc) -->";
const OPS_END = "<!-- END GENERATED: operations -->";

const ROOT = join(import.meta.dir, "..");
export const LEDGER_DOC = join(ROOT, "docs", "testing", "m2-ledger.md");
export const LEDGER_DIR = join(ROOT, "docs", "testing", "m2-ledger");

function compareNames(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

export function loadAreas(dir = LEDGER_DIR): LedgerOperation[] {
  const ops: LedgerOperation[] = [];
  const seen = new Map<string, string>();
  for (const file of readdirSync(dir).filter(f => f.endsWith(".json")).sort()) {
    const data = JSON.parse(readFileSync(join(dir, file), "utf8")) as LedgerArea;
    const area = file.slice(0, -".json".length);
    if (data.area !== area) throw new Error(`${file}: "area" must be "${area}"`);
    for (const op of data.operations) {
      if (op.name.split(".")[0] !== area) throw new Error(`${file}: ${op.name} does not belong to area ${area}`);
      if (!STATUSES.includes(op.status)) throw new Error(`${file}: ${op.name} has invalid status ${String(op.status)}`);
      if (!op.reason || /[\r\n]/.test(op.reason)) throw new Error(`${file}: ${op.name} needs a single-line reason`);
      if (op.exception !== undefined && (typeof op.exception !== "string" || !op.exception.trim() || /[\r\n]/.test(op.exception))) throw new Error(`${file}: ${op.name} needs a single-line exception reason`);
      if (op.exception !== undefined && op.status !== "native") throw new Error(`${file}: ${op.name} has an exception but is not native`);
      if (/[\r\n]/.test(op.slice ?? "") || /[\r\n]/.test(op.route ?? "")) throw new Error(`${file}: ${op.name} has a multi-line slice or route`);
      const prior = seen.get(op.name);
      if (prior) throw new Error(`${file}: ${op.name} is already listed in ${prior}`);
      seen.set(op.name, file);
      ops.push(op);
    }
  }
  return ops.sort((a, b) => compareNames(a.name, b.name));
}

export function routeCell(op: LedgerOperation): string {
  if (op.route) return op.route;
  if (op.status === "forwarded") return "TS-forwarded";
  const parts = [op.slice ?? "", op.status === "selective" ? "selective" : ""].filter(Boolean);
  return parts.length ? `Native (${parts.join(", ")})` : "Native";
}

export function renderOperations(ops: readonly LedgerOperation[]): string {
  const lines = ["| Operation | M2 P3-D route | Retained TypeScript caller or reason |", "| --- | --- | --- |"];
  for (const op of ops) lines.push(`| \`${op.name}\` | ${routeCell(op)} | ${op.reason}${op.exception ? ` **Core-on exception:** ${op.exception}` : ""} |`);
  return lines.join("\n");
}

export interface LedgerTotals {
  native: number;
  selective: number;
  forwarded: number;
  total: number;
  selectiveOps: string[];
}

/** Native counts every operation Rust registers, Selective included. */
export function computeTotals(ops: readonly LedgerOperation[]): LedgerTotals {
  const selectiveOps = ops.filter(o => o.status === "selective").map(o => o.name).sort(compareNames);
  const forwarded = ops.filter(o => o.status === "forwarded").length;
  return { native: ops.length - forwarded, selective: selectiveOps.length, forwarded, total: ops.length, selectiveOps };
}

export function renderTotals(totals: LedgerTotals): string {
  return [
    `native: ${totals.native} of ${totals.total}`,
    `selective: ${totals.selective}`,
    `forwarded: ${totals.forwarded}`,
    `selective operations: ${totals.selectiveOps.join(", ")}`,
  ].join("\n");
}

function replaceBlock(doc: string, begin: string, end: string, body: string): string {
  const start = doc.indexOf(begin);
  const stop = doc.indexOf(end);
  if (start < 0 || stop < start || doc.indexOf(begin, start + 1) >= 0 || doc.indexOf(end, stop + 1) >= 0) {
    throw new Error(`m2-ledger.md needs exactly one "${begin}" before exactly one "${end}"`);
  }
  return doc.slice(0, start + begin.length) + "\n" + body + "\n" + doc.slice(stop);
}

export function renderLedgerDoc(current: string, ops: readonly LedgerOperation[]): string {
  return replaceBlock(current, OPS_BEGIN, OPS_END, renderOperations(ops));
}

if (import.meta.main) {
  const ops = loadAreas();
  const current = readFileSync(LEDGER_DOC, "utf8");
  const next = renderLedgerDoc(current, ops);
  if (process.argv.includes("--totals")) {
    const totals = computeTotals(ops);
    console.log(process.argv.includes("--json") ? JSON.stringify(totals) : renderTotals(totals));
  } else if (process.argv.includes("--check")) {
    if (next !== current) {
      console.error("docs/testing/m2-ledger.md is out of date; run bun run ledger:doc");
      process.exitCode = 1;
    }
  } else if (next !== current) {
    writeFileSync(LEDGER_DOC, next);
  }
}
