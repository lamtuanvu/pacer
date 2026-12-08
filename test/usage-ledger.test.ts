import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readdirSync, readFileSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fakeCtx } from "./helpers";
import { deleteLedger, ledgerPath, listLedgerOwners, readLedger, sweepLedgerTmps, writeLedger, type LedgerOwner, type LedgerReading } from "../src/usage/ledger";
import type { UsageWindow } from "../src/types";

const NOW = 1_800_000_000;
const owner: LedgerOwner = { kind: "login", id: "a1b2c3" };
const weekly = (usedPct: number): UsageWindow => ({ name: "weekly", usedPct, resetsAt: NOW + 86400, lengthS: 604800, paced: true });
const fiveHour = (usedPct: number): UsageWindow => ({ name: "5h", usedPct, resetsAt: NOW + 3600, lengthS: 18000, paced: false });
const reading = (capturedAt: number, windows: UsageWindow[] = [weekly(29), fiveHour(25)]): LedgerReading =>
  ({ capturedAt, source: "status-line", windows });

test("writes then reads one reading, privately", () => {
  const ctx = fakeCtx({ now: NOW });
  expect(writeLedger(ctx, "claude", owner, reading(NOW))).toBe("written");
  expect(readLedger(ctx, "claude", owner.id)).toEqual({ ...reading(NOW), spendUsd: null });
  const path = ledgerPath(ctx, "claude", owner.id);
  expect(path).toBe(join(ctx.pacerHome, "usage", "claude", "a1b2c3.json"));
  expect(statSync(path).mode & 0o777).toBe(0o600);
  expect(statSync(dirname(path)).mode & 0o777).toBe(0o700);
  const file = JSON.parse(readFileSync(path, "utf8"));
  expect(file).toMatchObject({ schema: 1, agent: "claude", owner });
  expect(Object.keys(file).sort()).toEqual(["agent", "capturedAt", "owner", "schema", "source", "spendUsd", "windows"]);
});

test("an older capture does not replace a newer one", () => {
  const ctx = fakeCtx({ now: NOW });
  writeLedger(ctx, "claude", owner, reading(NOW - 100, [weekly(40)]));
  expect(writeLedger(ctx, "claude", owner, reading(NOW - 200, [weekly(10)]))).toBe("older");
  expect(writeLedger(ctx, "claude", owner, reading(NOW - 100, [weekly(11)]))).toBe("older");
  expect(readLedger(ctx, "claude", owner.id)?.windows[0].usedPct).toBe(40);
});

test("a capture from the future is rejected", () => {
  const ctx = fakeCtx({ now: NOW });
  expect(writeLedger(ctx, "claude", owner, reading(NOW + 5))).toBe("rejected");
  expect(existsSync(ledgerPath(ctx, "claude", owner.id))).toBe(false);
});

test("an unchanged reading is rewritten at most every 30 s; a changed one at once", () => {
  const ctx = fakeCtx({ now: NOW });
  writeLedger(ctx, "claude", owner, reading(NOW));
  expect(writeLedger({ ...ctx, now: NOW + 10 }, "claude", owner, reading(NOW + 10))).toBe("unchanged");
  expect(readLedger(ctx, "claude", owner.id)?.capturedAt).toBe(NOW);
  expect(writeLedger({ ...ctx, now: NOW + 12 }, "claude", owner, reading(NOW + 12, [weekly(30), fiveHour(25)]))).toBe("written");
  expect(readLedger(ctx, "claude", owner.id)?.capturedAt).toBe(NOW + 12);
  expect(writeLedger({ ...ctx, now: NOW + 43 }, "claude", owner, reading(NOW + 43, [weekly(30), fiveHour(25)]))).toBe("written");
  expect(readLedger(ctx, "claude", owner.id)?.capturedAt).toBe(NOW + 43);
});

test("a window name appears once and a reading replaces every window", () => {
  const ctx = fakeCtx({ now: NOW });
  writeLedger(ctx, "claude", owner, reading(NOW - 60, [weekly(10), fiveHour(5), weekly(12)]));
  expect(readLedger(ctx, "claude", owner.id)?.windows.map(w => [w.name, w.usedPct])).toEqual([["5h", 5], ["weekly", 12]]);
  writeLedger(ctx, "claude", owner, reading(NOW, [weekly(13)]));
  expect(readLedger(ctx, "claude", owner.id)?.windows.map(w => [w.name, w.usedPct])).toEqual([["weekly", 13]]);
});

test("a stale flag on an incoming window is not stored", () => {
  const ctx = fakeCtx({ now: NOW });
  writeLedger(ctx, "claude", owner, reading(NOW, [{ ...weekly(10), stale: true }]));
  expect(readFileSync(ledgerPath(ctx, "claude", owner.id), "utf8")).not.toContain("stale");
});

test("a damaged file reads as no reading and is replaced; a newer schema is left alone", () => {
  const ctx = fakeCtx({ now: NOW });
  const path = ledgerPath(ctx, "claude", owner.id);
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, "{not json");
  expect(readLedger(ctx, "claude", owner.id)).toBeNull();
  expect(writeLedger(ctx, "claude", owner, reading(NOW - 10))).toBe("written");
  const newer = JSON.stringify({ schema: 2, agent: "claude", owner, capturedAt: NOW - 500, source: "status-line", windows: [], extra: true });
  writeFileSync(path, newer);
  expect(readLedger(ctx, "claude", owner.id)).toBeNull();
  expect(writeLedger(ctx, "claude", owner, reading(NOW))).toBe("rejected");
  expect(readFileSync(path, "utf8")).toBe(newer);
});

test("invalid readings and owner ids are rejected", () => {
  const ctx = fakeCtx({ now: NOW });
  expect(writeLedger(ctx, "claude", { kind: "login", id: "../escape" }, reading(NOW))).toBe("rejected");
  expect(readLedger(ctx, "claude", "../escape")).toBeNull();
  expect(writeLedger(ctx, "claude", owner, reading(NOW, [{ ...weekly(10), usedPct: Number.NaN }]))).toBe("rejected");
  expect(writeLedger(ctx, "claude", owner, reading(Number.NaN))).toBe("rejected");
  expect(existsSync(join(ctx.pacerHome, "usage"))).toBe(false);
});

test("a read-only context writes nothing", () => {
  const ctx = fakeCtx({ now: NOW });
  expect(writeLedger({ ...ctx, readOnly: true }, "claude", owner, reading(NOW))).toBe("skipped");
  expect(existsSync(ledgerPath(ctx, "claude", owner.id))).toBe(false);
});

test("many writers leave one valid file, the newest reading and no temp files", async () => {
  const ctx = fakeCtx({ now: NOW });
  await Promise.all(Array.from({ length: 50 }, (_, i) => Promise.resolve().then(() =>
    writeLedger(ctx, "claude", owner, reading(NOW - 50 + i, [weekly(i)])))));
  expect(readLedger(ctx, "claude", owner.id)).toMatchObject({ capturedAt: NOW - 1, windows: [{ usedPct: 49 }] });
  expect(readdirSync(dirname(ledgerPath(ctx, "claude", owner.id)))).toEqual(["a1b2c3.json"]);
});

test("leftover temp files are swept, owners are listed and deleted", () => {
  const ctx = fakeCtx({ now: NOW });
  writeLedger(ctx, "codex", { kind: "folder", id: "f1" }, reading(NOW));
  writeLedger(ctx, "codex", { kind: "folder", id: "f2" }, reading(NOW));
  const dir = join(ctx.pacerHome, "usage", "codex");
  writeFileSync(join(dir, "f1.json.123.dead.tmp"), "");
  writeFileSync(join(dir, "f2.json.456.live.tmp"), "");
  utimesSync(join(dir, "f1.json.123.dead.tmp"), NOW - 7200, NOW - 7200);
  utimesSync(join(dir, "f2.json.456.live.tmp"), NOW - 60, NOW - 60);
  // A young temp file may belong to a writer about to rename it.
  expect(sweepLedgerTmps(ctx, NOW * 1000)).toBe(1);
  expect(existsSync(join(dir, "f2.json.456.live.tmp"))).toBe(true);
  expect(sweepLedgerTmps(ctx, (NOW + 7200) * 1000)).toBe(1);
  expect(listLedgerOwners(ctx, "codex")).toEqual(["f1", "f2"]);
  deleteLedger(ctx, "codex", "f1");
  expect(listLedgerOwners(ctx, "codex")).toEqual(["f2"]);
  expect(listLedgerOwners(ctx, "claude")).toEqual([]);
});

test("separate processes writing one owner leave a valid file, a recent reading and no temp files", async () => {
  const ctx = fakeCtx({ now: NOW });
  const script = `
    import { writeLedger } from ${JSON.stringify(join(import.meta.dir, "..", "src", "usage", "ledger.ts"))};
    const [home, at] = process.argv.slice(2);
    const result = writeLedger({ pacerHome: home, now: ${NOW} }, "claude", { kind: "login", id: "a1b2c3" },
      { capturedAt: Number(at), source: "status-line", windows: [{ name: "weekly", usedPct: Number(at) - ${NOW - 100}, resetsAt: null, lengthS: 604800, paced: true }] });
    if (!["written", "older", "unchanged"].includes(result)) process.exit(3);
  `;
  const file = join(ctx.home, "ledger-writer.ts");
  writeFileSync(file, script);
  const count = 16;
  const exits = await Promise.all(Array.from({ length: count }, (_, i) =>
    Bun.spawn([process.execPath, "--no-env-file", file, ctx.pacerHome, String(NOW - count + 1 + i)], { stdout: "ignore", stderr: "inherit" }).exited));
  expect(exits).toEqual(Array(count).fill(0));
  const stored = readLedger(ctx, "claude", owner.id);
  // No lock: writers racing in the same instant may leave one of the last few captures, never a torn or old file.
  expect(stored).not.toBeNull();
  expect(stored!.capturedAt).toBeGreaterThan(NOW - count);
  expect(stored!.capturedAt).toBeLessThanOrEqual(NOW);
  expect(readdirSync(dirname(ledgerPath(ctx, "claude", owner.id)))).toEqual(["a1b2c3.json"]);
}, 60_000);
