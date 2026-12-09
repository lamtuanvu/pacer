import { expect, test } from "bun:test";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx } from "./helpers";
import { loadStrategy } from "../src/config/strategy";
import type { Ctx } from "../src/types";
import { ledgerPath, listLedgerOwners, writeLedger } from "../src/usage/ledger";
import { pruneLedger, removeLegacyUsageStore, unlinkedLedgerOwners } from "../src/usage/ledger-lifecycle";
import { accountOwners, claudeOwner } from "../src/usage/owner";

const NOW = 1_800_000_000;
const WEEK = 7 * 86400;
function signIn(ctx: Ctx, folder: string, id: string) {
  mkdirSync(folder, { recursive: true });
  writeFileSync(folder === join(ctx.home, ".claude") ? join(ctx.home, ".claude.json") : join(folder, ".claude.json"),
    JSON.stringify({ oauthAccount: { accountUuid: `acct-${id}`, organizationUuid: `org-${id}` } }));
}
function setup() {
  const ctx = fakeCtx({ now: NOW });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), `
planner: claude-code
accounts:
  claude-code: {kind: claude}
  twin: {kind: claude, home: "${join(ctx.home, "twin")}"}
  other: {kind: claude, home: "${join(ctx.home, "other")}"}
routing:
  - default: [claude-code#twin]
`);
  signIn(ctx, join(ctx.home, ".claude"), "a"); signIn(ctx, join(ctx.home, "twin"), "a"); signIn(ctx, join(ctx.home, "other"), "b");
  const s = loadStrategy(ctx);
  const file = (name: string, at = NOW - 10) => { const [own] = accountOwners(ctx, s.accounts[name]); writeLedger(ctx, own.agent, own.owner, { capturedAt: at, source: "status-line", windows: [] }); return ledgerPath(ctx, own.agent, own.owner.id); };
  return { ctx, s, file };
}

test("a reading no account reads is listed as unlinked and pruned after a week", () => {
  const { ctx, file } = setup();
  const kept = file("claude-code", NOW - 30 * 86400);
  const stranger = claudeOwner(ctx, join(ctx.home, "stranger"));
  writeLedger(ctx, "claude", stranger, { capturedAt: NOW - 60, source: "status-line", windows: [] });
  expect(unlinkedLedgerOwners(ctx)).toEqual([{ agent: "claude", id: stranger.id }]);
  expect(pruneLedger(ctx)).toEqual([]);
  expect(pruneLedger({ ...ctx, now: NOW + WEEK - 61 })).toEqual([]);
  expect(pruneLedger({ ...ctx, now: NOW + WEEK, readOnly: true })).toEqual([]);
  expect(pruneLedger({ ...ctx, now: NOW + WEEK })).toEqual([`claude/${stranger.id}`]);
  // An account's own reading is kept however old it is.
  expect(existsSync(kept)).toBe(true);
  expect(listLedgerOwners(ctx, "claude")).toHaveLength(1);
  expect(unlinkedLedgerOwners(ctx)).toEqual([]);
});

test("the pre-ledger usage store is removed", () => {
  const ctx = fakeCtx({ now: NOW });
  const dir = join(ctx.pacerHome, "state", "usage");
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "abc.json"), "{}");
  removeLegacyUsageStore({ ...ctx, readOnly: true });
  expect(existsSync(dir)).toBe(true);
  removeLegacyUsageStore(ctx);
  expect(existsSync(dir)).toBe(false);
  removeLegacyUsageStore(ctx);
});

test("the pre-ledger Claude caches and the remote Codex cache are deleted at start; other cache files stay", () => {
  const { ctx } = setup();
  const cache = join(ctx.pacerHome, "cache");
  mkdirSync(join(cache, "remote-usage"), { recursive: true });
  const old = ["claude-rate-limits.json", "claude-rate-limits.work.json", "claude-rate-limits.a%20b.json", join("remote-usage", "codex.json")];
  const kept = ["arkcli-usage-plan.json", "claude-rate-limits.json.9.tmp", "claude-rate-limits-notes.txt"];
  for (const name of [...old, ...kept]) writeFileSync(join(cache, name), "{}");
  removeLegacyUsageStore({ ...ctx, readOnly: true });
  for (const name of old) expect(existsSync(join(cache, name))).toBe(true);
  removeLegacyUsageStore(ctx);
  for (const name of old) expect(existsSync(join(cache, name))).toBe(false);
  expect(existsSync(join(cache, "remote-usage"))).toBe(false);
  for (const name of kept) expect(existsSync(join(cache, name))).toBe(true);
});

test("account.list says where each reading lives without exposing an owner id", async () => {
  const { list } = await import("../src/core/accounts");
  const { ctx } = setup();
  const stranger = claudeOwner(ctx, join(ctx.home, "stranger"));
  writeLedger(ctx, "claude", stranger, { capturedAt: NOW - 60, source: "status-line", windows: [] });
  const rows = await list(ctx);
  const diagnostics = (name: string) => rows.find(row => row.name === name)!.diagnostics;
  expect(diagnostics("claude-code")).toMatchObject({ owner: { kind: "login", shared: true }, unlinkedOwners: 1 });
  expect(diagnostics("twin")).toMatchObject({ owner: { kind: "login", shared: true }, unlinkedOwners: 1 });
  expect(diagnostics("other")).toMatchObject({ owner: { kind: "login", shared: false }, unlinkedOwners: 1 });
  expect(JSON.stringify(rows)).not.toContain(stranger.id);
  for (const { owner } of accountOwners(ctx, loadStrategy(ctx).accounts.other)) expect(JSON.stringify(rows)).not.toContain(owner.id);
});

test("a reading outlives its account and is pruned only once nothing reads it for a week", async () => {
  const { remove } = await import("../src/core/accounts");
  const { ctx, file } = setup();
  const shared = file("claude-code"), alone = file("other");
  // An inactive strategy still has an account on the removed account's login.
  mkdirSync(join(ctx.pacerHome, "strategies"), { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategies", "spare.yaml"), `planner: claude-code\naccounts:\n  claude-code: {kind: claude}\n  kept: {kind: claude, home: "${join(ctx.home, "other")}"}\nrouting:\n  - default: [claude-code#kept]\n`);
  await remove(ctx, "other");
  expect(existsSync(alone)).toBe(true);
  expect(pruneLedger({ ...ctx, now: NOW + 30 * 86400 })).toEqual([]);
  // Once no strategy reads it, it ages out.
  writeFileSync(join(ctx.pacerHome, "strategies", "spare.yaml"), "planner: claude-code\naccounts:\n  claude-code: {kind: claude}\nrouting:\n  - default: [claude-code]\n");
  expect(pruneLedger(ctx)).toEqual([]);
  expect(pruneLedger({ ...ctx, now: NOW + WEEK })).toHaveLength(1);
  expect(existsSync(alone)).toBe(false);
  expect(existsSync(shared)).toBe(true);
});
