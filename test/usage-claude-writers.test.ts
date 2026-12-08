import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx } from "./helpers";
import type { AccountCfg } from "../src/config/accounts";
import type { Ctx } from "../src/types";
import { captureClaudeRateLimits, statusLine } from "../src/install/statusline";
import { captureClaudeStreamUsage, claudeWindows } from "../src/usage/claude";
import { listLedgerOwners, readLedger } from "../src/usage/ledger";
import { claudeOwner, readAccountLedger } from "../src/usage/owner";

const NOW = 1_800_000_000;
const LOGIN_A = { accountUuid: "acct-aaaa", organizationUuid: "org-aaaa" };
const LOGIN_B = { accountUuid: "acct-bbbb", organizationUuid: "org-bbbb" };
function signIn(ctx: Ctx, folder: string, login: typeof LOGIN_A) {
  mkdirSync(folder, { recursive: true });
  writeFileSync(folder === join(ctx.home, ".claude") ? join(ctx.home, ".claude.json") : join(folder, ".claude.json"), JSON.stringify({ oauthAccount: login }));
}
const limits = (weekly: number, fiveHour: number | null = 12) => JSON.stringify({ rate_limits: {
  seven_day: { used_percentage: weekly, resets_at: NOW + 3 * 86400 },
  ...(fiveHour === null ? {} : { five_hour: { used_percentage: fiveHour, resets_at: NOW + 3600 } }),
} });
const account = (over: Partial<AccountCfg> = {}): AccountCfg => ({
  name: "claude-code", model: null, kind: "claude", source: "default", home: null, orcaAccount: null,
  usage: "quota", usageSource: "native", quotaSource: null, provider: null, weeklyUsd: null, weeklyTokens: null,
  cooldownS: 21600, allowPaid: false, ...over,
});
async function twoAccounts(ctx: Ctx) {
  const work = join(ctx.home, "claude-work");
  mkdirSync(ctx.pacerHome, { recursive: true });
  await Bun.write(join(ctx.pacerHome, "strategy.yaml"), `
planner: claude-code
accounts:
  claude-code: {kind: claude}
  claude-work: {kind: claude, home: "${work}"}
routing:
  - default: [claude-code#claude-work]
`);
  signIn(ctx, join(ctx.home, ".claude"), LOGIN_A);
  signIn(ctx, work, LOGIN_B);
  return { main: account(), work: account({ name: "claude-work", source: "pacer", home: work }), workFolder: work };
}
const session = (ctx: Ctx, folder: string | null, now = ctx.now): Ctx =>
  ({ ...ctx, now, env: { ...ctx.env, CLAUDE_CONFIG_DIR: folder ?? undefined } });
const pct = (ctx: Ctx, a: AccountCfg) => readAccountLedger(ctx, a).windows.find(w => w.name === "weekly")?.usedPct ?? null;
const oldCache = (ctx: Ctx, name?: string) => join(ctx.pacerHome, "cache", name ? `claude-rate-limits.${name}.json` : "claude-rate-limits.json");

test("Claude Code limits map to pacer's window names", () => {
  expect(claudeWindows({ seven_day: { used_percentage: 29, resets_at: NOW + 60 }, five_hour: { used_percentage: 25, resets_at: null }, seven_day_sonnet: { used_percentage: 3 } }))
    .toEqual([
      { name: "weekly", usedPct: 29, resetsAt: NOW + 60, lengthS: 604800, paced: true },
      { name: "5h", usedPct: 25, resetsAt: null, lengthS: 18000, paced: false },
    ]);
  expect(claudeWindows({ seven_day: { used_percentage: "40" } })).toEqual([{ name: "weekly", usedPct: null, resetsAt: null, lengthS: 604800, paced: true }]);
});

for (const order of ["default first", "work first"] as const) {
  test(`two folders on different logins keep their own figures (${order})`, async () => {
    const ctx = fakeCtx({ now: NOW });
    const { main, work, workFolder } = await twoAccounts(ctx);
    const writes = [() => captureClaudeRateLimits(session(ctx, null), limits(29)), () => captureClaudeRateLimits(session(ctx, workFolder), limits(97))];
    for (const write of order === "default first" ? writes : writes.reverse()) expect(write()).toBe(true);
    expect(pct(ctx, main)).toBe(29);
    expect(pct(ctx, work)).toBe(97);
    expect((await Bun.file(oldCache(ctx)).json()).seven_day.used_percentage).toBe(29);
    expect((await Bun.file(oldCache(ctx, "claude-work")).json()).seven_day.used_percentage).toBe(97);
  });
}

test("a session in a folder no account uses updates the account that shares its login", async () => {
  const ctx = fakeCtx({ now: NOW });
  const { main, work } = await twoAccounts(ctx);
  const elsewhere = join(ctx.home, "profiles", "p1");
  signIn(ctx, elsewhere, LOGIN_B);
  expect(captureClaudeRateLimits(session(ctx, elsewhere), limits(61))).toBe(true);
  expect(pct(ctx, work)).toBe(61);
  expect(pct(ctx, main)).toBeNull();
  expect((await Bun.file(oldCache(ctx, "claude-work")).json()).seven_day.used_percentage).toBe(61);
  expect(existsSync(oldCache(ctx))).toBe(false);
});

test("a session whose login belongs to no account changes no account", async () => {
  const ctx = fakeCtx({ now: NOW });
  const { main, work } = await twoAccounts(ctx);
  const elsewhere = join(ctx.home, "profiles", "p2");
  signIn(ctx, elsewhere, { accountUuid: "acct-cccc", organizationUuid: "org-cccc" });
  const line = await statusLine(session(ctx, elsewhere), limits(88));
  expect(pct(ctx, main)).toBeNull();
  expect(pct(ctx, work)).toBeNull();
  expect(existsSync(join(ctx.pacerHome, "cache"))).toBe(false);
  expect(listLedgerOwners(ctx, "claude")).toEqual([claudeOwner(ctx, elsewhere).id]);
  expect(readLedger(ctx, "claude", claudeOwner(ctx, elsewhere).id)?.windows[0].usedPct).toBe(88);
  expect(line).not.toContain("CLAUDE_CONFIG_DIR");
});

test("a payload without a five-hour window keeps the earlier one as a reading of its own time", async () => {
  const ctx = fakeCtx({ now: NOW });
  const { main } = await twoAccounts(ctx);
  captureClaudeRateLimits(session(ctx, null, NOW - 100), limits(20, 5));
  captureClaudeRateLimits(session(ctx, null), limits(21, null));
  const filed = readAccountLedger(ctx, main);
  expect(filed.capturedAt).toBe(NOW);
  expect(filed.windows.map(w => [w.name, w.usedPct])).toEqual([["weekly", 21]]);
  expect(filed.alternatives).toEqual([{ capturedAt: NOW - 100, stale: false, source: "status-line",
    windows: [{ name: "5h", usedPct: 5, resetsAt: NOW + 3600, lengthS: 18000, paced: false }] }]);
});

test("an older session cannot overwrite a newer reading of the same login", async () => {
  const ctx = fakeCtx({ now: NOW });
  const { main } = await twoAccounts(ctx);
  captureClaudeRateLimits(session(ctx, null), limits(30));
  captureClaudeRateLimits(session(ctx, null, NOW - 600), limits(10));
  expect(pct(ctx, main)).toBe(30);
  expect(readdirSync(join(ctx.pacerHome, "usage", "claude")).filter(name => name.endsWith(".tmp"))).toEqual([]);
});

test("a pacer-run Claude task files its rate-limit event under the account's login", async () => {
  const ctx = fakeCtx({ now: NOW });
  const { main, work } = await twoAccounts(ctx);
  const event = JSON.stringify({ type: "rate_limit_event", rate_limit_info: { unifiedWindows: { seven_day: { utilization: 0.42, resetsAt: NOW + 86400 } } } });
  expect(captureClaudeStreamUsage(ctx, work, event)).toBe(true);
  expect(readAccountLedger(ctx, work)).toMatchObject({ source: "session-log", capturedAt: NOW, windows: [{ name: "weekly", usedPct: 42 }] });
  expect(pct(ctx, main)).toBeNull();
});

test("the ledger and the current read path report the same Claude reading", async () => {
  const { fakeCtx: pluginCtx, cleanupUsageFixtures } = await import("./usage-plugin-fixtures");
  const { readAccountUsage } = await import("../src/usage/index");
  const ctx = pluginCtx({ now: NOW });
  try {
    const { main, work, workFolder } = await twoAccounts(ctx);
    captureClaudeRateLimits(session(ctx, null), limits(29, 25));
    captureClaudeRateLimits(session(ctx, workFolder), limits(97, null));
    for (const a of [main, work]) {
      const old = await readAccountUsage(ctx, a, []);
      const filed = readAccountLedger(ctx, a);
      expect(old.error).toBeUndefined();
      expect(filed.windows).toEqual(old.windows.map(({ stale: _stale, ...w }) => w));
      expect(filed.capturedAt).toBe(old.capturedAt);
      expect(filed.source).toBe(old.source);
    }
  } finally { await cleanupUsageFixtures(); }
});

test("a token session and a ledger that cannot be written never touch another account", async () => {
  const ctx = fakeCtx({ now: NOW });
  const { main, work } = await twoAccounts(ctx);
  const token = { ...session(ctx, null), env: { ...ctx.env, CLAUDE_CODE_OAUTH_TOKEN: "synthetic-token" } };
  expect(captureClaudeRateLimits(token, limits(77))).toBe(true);
  expect(pct(ctx, main)).toBeNull();
  expect(pct(ctx, work)).toBeNull();
  expect(existsSync(join(ctx.pacerHome, "cache"))).toBe(false);
  // A ledger folder that cannot be created does not undo the capture the current readers use.
  const blocked = fakeCtx({ now: NOW });
  await twoAccounts(blocked);
  writeFileSync(join(blocked.pacerHome, "usage"), "not a directory");
  expect(captureClaudeRateLimits(session(blocked, null), limits(31))).toBe(true);
  expect((await Bun.file(oldCache(blocked)).json()).seven_day.used_percentage).toBe(31);
  const event = JSON.stringify({ type: "rate_limit_event", rate_limit_info: { unifiedWindows: { seven_day: { utilization: 0.42, resetsAt: NOW + 86400 } } } });
  expect(captureClaudeStreamUsage(blocked, main, event)).toBe(true);
});
