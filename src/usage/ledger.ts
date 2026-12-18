import { chmodSync, closeSync, lstatSync, mkdirSync, openSync, readdirSync, readFileSync, renameSync, rmSync, writeSync } from "node:fs";
import { dirname, join } from "node:path";
import { randomUUID } from "node:crypto";
import type { Ctx, UsageSource, UsageWindow } from "../types";
import { EXHAUSTED_PCT, staleAfterS } from "./freshness";

/**
 * The usage ledger: one file per owner under `$PACER_HOME/usage/<agent>/<owner-id>.json`.
 * It holds the last good reading and nothing else: no staleness flag, no error, no history.
 * Writers replace the whole reading; the newest capture wins. Readers read it directly.
 */
export type LedgerAgent = "claude" | "codex" | "endpoint";
export interface LedgerOwner { kind: "login" | "folder" | "account"; id: string }
/** A window in the ledger. `capturedAt` is present only when the window is older than its reading (see `writeLedger`). */
export type LedgerWindow = UsageWindow & { capturedAt?: number };
export interface LedgerReading { capturedAt: number; source: UsageSource; windows: LedgerWindow[]; spendUsd?: number | null }
export type LedgerWrite = "written" | "older" | "unchanged" | "rejected" | "skipped";

const SCHEMA = 1;
/** An unchanged reading is rewritten at most this often, so a busy status line does not churn the disk. */
const REWRITE_AFTER_S = 30;
const OWNER_ID = /^[a-z0-9-]{1,80}$/;
const SOURCES: readonly UsageSource[] = ["status-line", "session-log", "provider-cli", "metered", "reactive", "unmetered"];

interface LedgerFile extends LedgerReading { schema: number; agent: LedgerAgent; owner: LedgerOwner }

export function ledgerPath(ctx: Pick<Ctx, "pacerHome">, agent: LedgerAgent, ownerId: string): string {
  if (!OWNER_ID.test(ownerId)) throw new Error("invalid usage ledger owner id");
  return join(ctx.pacerHome, "usage", agent, `${ownerId}.json`);
}

const finiteOrNull = (value: unknown): value is number | null => value === null || typeof value === "number" && Number.isFinite(value);

function validWindow(w: unknown): w is UsageWindow {
  if (!w || typeof w !== "object") return false;
  const v = w as Record<string, unknown>;
  return typeof v.name === "string" && v.name.length > 0
    && finiteOrNull(v.usedPct) && (v.usedPct === null || v.usedPct >= 0)
    && finiteOrNull(v.resetsAt)
    && typeof v.lengthS === "number" && Number.isFinite(v.lengthS) && v.lengthS >= 0
    && typeof v.paced === "boolean";
}

/** Only the fields the ledger stores; a name appears once and the last one given wins. */
function normalize(reading: LedgerReading): LedgerReading | null {
  if (typeof reading.capturedAt !== "number" || !Number.isFinite(reading.capturedAt)) return null;
  if (!SOURCES.includes(reading.source) || !Array.isArray(reading.windows) || !reading.windows.every(validWindow)) return null;
  const spend = reading.spendUsd;
  if (spend !== undefined && spend !== null && !(typeof spend === "number" && Number.isFinite(spend) && spend >= 0)) return null;
  const byName = new Map<string, LedgerWindow>();
  for (const w of reading.windows as LedgerWindow[]) {
    byName.delete(w.name);
    // A window keeps a capture time of its own only when it is older than the reading it sits in.
    const own = typeof w.capturedAt === "number" && Number.isFinite(w.capturedAt) && w.capturedAt < reading.capturedAt ? { capturedAt: w.capturedAt } : {};
    byName.set(w.name, { name: w.name, usedPct: w.usedPct, resetsAt: w.resetsAt, lengthS: w.lengthS, paced: w.paced, ...own });
  }
  return { capturedAt: reading.capturedAt, source: reading.source, windows: [...byName.values()], spendUsd: spend ?? null };
}

type Stored = { state: "none" } | { state: "unreadable" } | { state: "ok"; reading: LedgerReading };

function load(path: string): Stored {
  let text: string;
  try { text = readFileSync(path, "utf8"); } catch (error) {
    return (error as NodeJS.ErrnoException).code === "ENOENT" ? { state: "none" } : { state: "unreadable" };
  }
  let value: unknown;
  try { value = JSON.parse(text); } catch { return { state: "unreadable" }; }
  if (!value || typeof value !== "object" || (value as LedgerFile).schema !== SCHEMA) return { state: "unreadable" };
  const reading = normalize(value as LedgerFile);
  return reading ? { state: "ok", reading } : { state: "unreadable" };
}

/** The owner's last good reading, or null when there is none or the file cannot be understood. */
export function readLedger(ctx: Pick<Ctx, "pacerHome">, agent: LedgerAgent, ownerId: string): LedgerReading | null {
  if (!OWNER_ID.test(ownerId)) return null;
  const stored = load(ledgerPath(ctx, agent, ownerId));
  return stored.state === "ok" ? stored.reading : null;
}

const shape = (r: LedgerReading) => JSON.stringify([r.windows, r.source, r.spendUsd ?? null]);

/**
 * A window the new reading does not report stays, under its own capture time, while it still
 * says something: it is inside its freshness cap, or it was exhausted and has not reset. A
 * source may report fewer windows than another (Claude Code's task stream reports the week
 * only), and that must not erase a five-hour limit a session reported minutes ago.
 */
function carried(stored: LedgerReading, next: LedgerReading): LedgerWindow[] {
  const reported = new Set(next.windows.map(w => w.name));
  return stored.windows.filter(w => {
    if (reported.has(w.name)) return false;
    const at = w.capturedAt ?? stored.capturedAt;
    if (w.resetsAt !== null && w.resetsAt <= next.capturedAt) return false;
    const fresh = next.capturedAt - at < staleAfterS(w);
    const exhausted = w.usedPct !== null && w.usedPct >= EXHAUSTED_PCT && w.resetsAt !== null;
    return fresh || exhausted;
  }).map(w => ({ ...w, capturedAt: w.capturedAt ?? stored.capturedAt }));
}

/**
 * Replace the owner's reading when this capture is newer. Every window the reading reports
 * is replaced; one it omits is kept only as `carried` allows. There is no lock: the rename is
 * atomic, so the file is always one complete reading. A file written by a newer schema is
 * left alone; a damaged schema-1 file is replaced. `asked` marks a reading collected on an
 * explicit refresh.
 */
export function writeLedger(ctx: Pick<Ctx, "pacerHome" | "now" | "readOnly">, agent: LedgerAgent, owner: LedgerOwner, reading: LedgerReading, asked = false): LedgerWrite {
  // Incoming windows all belong to this capture; only the ledger assigns a window an older time.
  const incoming = normalize({ ...reading, windows: Array.isArray(reading.windows) ? reading.windows.map(({ capturedAt: _own, ...w }: LedgerWindow) => w) : reading.windows });
  if (!incoming || !OWNER_ID.test(owner.id) || incoming.capturedAt > ctx.now) return "rejected";
  let next = incoming;
  const path = ledgerPath(ctx, agent, owner.id);
  const stored = load(path);
  if (stored.state === "unreadable" && newerSchema(path)) return "rejected";
  // A writer's clock is its start time, so a slow process must never treat a newer stored capture as replaceable.
  if (stored.state === "ok") {
    if (next.capturedAt <= stored.reading.capturedAt) return "older";
    next = { ...incoming, windows: [...incoming.windows, ...carried(stored.reading, incoming)] };
    // Passive reports repeat every few seconds, so an identical one is not rewritten at once. A reading
    // someone asked for is always recorded: its capture time is the answer to "is this current?".
    if (!asked && shape(next) === shape(stored.reading) && next.capturedAt - stored.reading.capturedAt < REWRITE_AFTER_S) return "unchanged";
  }
  if (ctx.readOnly) return "skipped";
  const dir = dirname(path);
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  chmodSync(dirname(dir), 0o700);
  chmodSync(dir, 0o700);
  const file: LedgerFile = { schema: SCHEMA, agent, owner: { kind: owner.kind, id: owner.id }, ...next };
  const temp = `${path}.${process.pid}.${randomUUID()}.tmp`;
  try {
    const fd = openSync(temp, "wx", 0o600);
    try { writeSync(fd, JSON.stringify(file)); } finally { closeSync(fd); }
    renameSync(temp, path);
  } finally { rmSync(temp, { force: true }); }
  return "written";
}

function newerSchema(path: string): boolean {
  try {
    const value = JSON.parse(readFileSync(path, "utf8")) as { schema?: unknown };
    return typeof value?.schema === "number" && value.schema > SCHEMA;
  } catch { return false; }
}

/** Owner ids that have a ledger file for this agent kind. */
export function listLedgerOwners(ctx: Pick<Ctx, "pacerHome">, agent: LedgerAgent): string[] {
  let names: string[];
  try { names = readdirSync(join(ctx.pacerHome, "usage", agent)); } catch { return []; }
  return names.filter(name => name.endsWith(".json")).map(name => name.slice(0, -".json".length)).filter(id => OWNER_ID.test(id)).sort();
}

export function deleteLedger(ctx: Pick<Ctx, "pacerHome" | "readOnly">, agent: LedgerAgent, ownerId: string): void {
  if (ctx.readOnly || !OWNER_ID.test(ownerId)) return;
  rmSync(ledgerPath(ctx, agent, ownerId), { force: true });
}

/** Remove hour-old temp files a killed writer left behind; a younger one may belong to a writer about to rename it. */
export function sweepLedgerTmps(ctx: Pick<Ctx, "pacerHome">, now = Date.now()): number {
  let removed = 0;
  for (const agent of ["claude", "codex", "endpoint"] as const) {
    const dir = join(ctx.pacerHome, "usage", agent);
    let names: string[];
    try { names = readdirSync(dir); } catch { continue; }
    for (const name of names) {
      if (!name.endsWith(".tmp")) continue;
      try {
        const entry = lstatSync(join(dir, name));
        if (!entry.isFile() || now - entry.mtimeMs <= 60 * 60 * 1000) continue;
        rmSync(join(dir, name), { force: true }); removed++;
      } catch { /* vanished */ }
    }
  }
  return removed;
}
