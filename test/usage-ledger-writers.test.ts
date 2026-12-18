import { afterEach, expect, test } from "bun:test";
import { existsSync, mkdirSync, utimesSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, cleanupUsageFixtures } from "./usage-plugin-fixtures";
import type { AccountCfg, RunnerCfg } from "../src/config/accounts";
import type { RunFn } from "../src/types";
import { readAccountUsage } from "../src/usage/index";
import { accountOwners, readAccountLedger } from "../src/usage/owner";
import { readLedger } from "../src/usage/ledger";

afterEach(cleanupUsageFixtures);

const account = (over: Partial<AccountCfg> = {}): AccountCfg => ({
  name: "opencode-go", model: "opencode-go/kimi-k2", kind: "endpoint", source: "opencode", home: null, orcaAccount: null,
  usage: "metered", usageSource: "metered", quotaSource: null, provider: null, weeklyUsd: null, weeklyTokens: 20_000_000,
  cooldownS: 21600, allowPaid: false, ...over,
});
const runner = (model: string | null, over: Partial<RunnerCfg> = {}): RunnerCfg =>
  ({ id: "opencode#go", name: "opencode#go", agent: "opencode", account: "opencode-go", host: null, model, ...over });
const STATS = JSON.stringify({ models: [
  { model: { id: "kimi-k2", providerID: "opencode-go" }, cost: 1.25, tokens: { input: 1_500_000, output: 400_000, reasoning: 100_000, cache: { read: 0, write: 0 } } },
] });
const codex = account({ name: "codex", kind: "codex", source: "default", model: null, usage: "quota", usageSource: "native", weeklyTokens: null });
function codexSession(home: string, at: number, used: number) {
  const dir = join(home, "sessions", "2026", "10");
  mkdirSync(dir, { recursive: true });
  const path = join(dir, "rollout-test.jsonl");
  writeFileSync(path, `${JSON.stringify({ timestamp: new Date(at * 1000).toISOString(), payload: { rate_limits: {
    primary: { used_percent: used, window_minutes: 300, resets_in_seconds: 3600 },
    secondary: { used_percent: 20, window_minutes: 10080, resets_at: at + 7200 },
  } } })}\n`);
  utimesSync(path, at, at);
}

test("a metered reading is filed under the account", async () => {
  const run: RunFn = async () => ({ code: 0, stdout: STATS, stderr: "" });
  const ctx = fakeCtx({ run });
  const read = await readAccountUsage(ctx, account(), [runner("opencode-go/kimi-k2")]);
  expect(read.error).toBeUndefined();
  const filed = readAccountLedger(ctx, account());
  expect(filed.windows).toEqual(read.windows);
  expect(filed.capturedAt).toBe(read.capturedAt);
  expect(filed.source).toBe("metered");
  expect(filed.spendUsd ?? null).toBe(read.spendUsd ?? null);
});

test("a failed read files nothing and leaves the last good reading", async () => {
  let fail = false;
  const run: RunFn = async () => fail ? { code: 1, stdout: "", stderr: "boom" } : { code: 0, stdout: STATS, stderr: "" };
  const ctx = fakeCtx({ run });
  await readAccountUsage(ctx, account(), [runner("opencode-go/kimi-k2")]);
  const before = readAccountLedger(ctx, account());
  fail = true;
  const later = { ...ctx, now: ctx.now + 4000 };
  const failed = await readAccountUsage(later, account(), [runner("opencode-go/kimi-k2")], true);
  expect(failed.error).toBeDefined();
  expect(readAccountLedger(later, account())).toEqual(before);
});

test("a first read that fails files nothing", async () => {
  const ctx = fakeCtx({ run: async () => ({ code: 1, stdout: "", stderr: "boom" }) });
  await readAccountUsage(ctx, account(), [runner("opencode-go/kimi-k2")]);
  expect(existsSync(join(ctx.pacerHome, "usage"))).toBe(false);
});

test("a Codex reading from its session logs is filed under its folder", async () => {
  const ctx = fakeCtx();
  codexSession(join(ctx.home, ".codex"), ctx.now - 30, 45);
  const read = await readAccountUsage(ctx, codex, [runner(null, { id: "codex", name: "codex", agent: "codex", account: "codex" })]);
  expect(read.windows.map(w => [w.name, w.usedPct])).toEqual([["5h", 45], ["weekly", 20]]);
  const [own] = accountOwners(ctx, codex);
  expect(own.owner.kind).toBe("folder");
  expect(readLedger(ctx, "codex", own.owner.id)).toMatchObject({ capturedAt: ctx.now - 30, source: "session-log",
    windows: [{ name: "5h", usedPct: 45 }, { name: "weekly", usedPct: 20 }] });
  expect(readAccountLedger(ctx, codex).windows).toEqual(read.windows);
});

test("a cache-only read and reactive or unmetered accounts file nothing", async () => {
  const ctx = fakeCtx();
  codexSession(join(ctx.home, ".codex"), ctx.now - 30, 45);
  await readAccountUsage(ctx, codex, [], false, true);
  await readAccountUsage(ctx, account({ name: "cursor", kind: "cursor", usage: "reactive", usageSource: "reactive" }), [runner("auto")]);
  await readAccountUsage(ctx, account({ name: "local", usage: "unmetered", usageSource: "unmetered" }), [runner(null)]);
  expect(existsSync(join(ctx.pacerHome, "usage"))).toBe(false);
});
