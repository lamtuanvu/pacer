import { createHash, randomBytes, timingSafeEqual } from "node:crypto";
import { chmodSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Ctx } from "../types";

/** `terminal` marks a session made for one call from a terminal: short, and never slid to a month. */
type RecordEntry = { hash: string; expiresAt: number; terminal?: true };
type Store = "codes" | "sessions";
export const SESSION_SECONDS = 30 * 86400;
/** A terminal's call is one call: its session is good for two minutes and renewed by use, so a long call's later requests are not cut off. */
export const TERMINAL_SESSION_SECONDS = 120;
const hash = (value: string) => createHash("sha256").update(value).digest("hex");

export function safeEqual(a: string, b: string): boolean {
  const left = Buffer.from(a), right = Buffer.from(b);
  return left.length === right.length && timingSafeEqual(left, right);
}

function read(ctx: Ctx, store: Store): RecordEntry[] {
  try {
    const records: unknown = JSON.parse(readFileSync(join(ctx.pacerHome, "app", `${store}.json`), "utf8"));
    if (!Array.isArray(records)) return [];
    return records.filter((r): r is RecordEntry => r && typeof r.hash === "string" && /^[a-f0-9]{64}$/.test(r.hash) && typeof r.expiresAt === "number" && r.expiresAt > ctx.now);
  } catch (e) {
    if ((e as NodeJS.ErrnoException).code === "ENOENT" || e instanceof SyntaxError) return [];
    throw e;
  }
}

function write(ctx: Ctx, store: Store, records: RecordEntry[]): void {
  const dir = join(ctx.pacerHome, "app");
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  chmodSync(dir, 0o700);
  const path = join(dir, `${store}.json`);
  const temp = join(dir, `.${store}.${randomBytes(12).toString("hex")}.tmp`);
  try {
    writeFileSync(temp, JSON.stringify(records) + "\n", { mode: 0o600, flag: "wx" });
    renameSync(temp, path);
  } finally { rmSync(temp, { force: true }); }
}

function create(ctx: Ctx, store: Store, seconds: number, terminal = false): string {
  const value = randomBytes(32).toString("hex");
  write(ctx, store, [...read(ctx, store), { hash: hash(value), expiresAt: ctx.now + seconds, ...(terminal ? { terminal: true as const } : {}) }]);
  return value;
}

export const createCode = (ctx: Ctx): string => create(ctx, "codes", 60);
export const createSession = (ctx: Ctx, o: { terminal?: boolean } = {}): string =>
  o.terminal ? create(ctx, "sessions", TERMINAL_SESSION_SECONDS, true) : create(ctx, "sessions", SESSION_SECONDS);

export function redeemCode(ctx: Ctx, code: string): boolean {
  const records = read(ctx, "codes"), digest = hash(code);
  const found = records.findIndex(r => safeEqual(r.hash, digest));
  if (found < 0) return false;
  records.splice(found, 1);
  write(ctx, "codes", records);
  return true;
}

export function checkSession(ctx: Ctx, value: string): boolean {
  const records = read(ctx, "sessions"), digest = hash(value);
  const record = records.find(r => safeEqual(r.hash, digest));
  if (!record) return false;
  if (record.terminal) {
    // Renewed by use, for two minutes at a time and at most every minute.
    if (record.expiresAt - ctx.now < TERMINAL_SESSION_SECONDS / 2) { record.expiresAt = ctx.now + TERMINAL_SESSION_SECONDS; write(ctx, "sessions", records); }
    return true;
  }
  // Slide the expiry at most once a day so ordinary requests don't rewrite the file.
  if (record.expiresAt - ctx.now < SESSION_SECONDS - 86400) { record.expiresAt = ctx.now + SESSION_SECONDS; write(ctx, "sessions", records); }
  return true;
}

/** Ends one session (a terminal's own, when its call is done); false when it was not there. */
export function endSession(ctx: Ctx, value: string): boolean {
  const digest = hash(value), records = read(ctx, "sessions"), kept = records.filter(r => !safeEqual(r.hash, digest));
  if (kept.length === records.length) return false;
  write(ctx, "sessions", kept);
  return true;
}

export function clearSessions(ctx: Ctx): void { write(ctx, "sessions", []); }
