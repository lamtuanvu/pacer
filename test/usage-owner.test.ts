import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx } from "./helpers";
import type { AccountCfg } from "../src/config/accounts";
import type { HostCfg } from "../src/config/hosts";
import type { Ctx } from "../src/types";
import { writeLedger } from "../src/usage/ledger";
import { accountOwners, claudeAccountOwner, claudeLoginOwner, claudeOwner, claudeSessionOwner, codexFolderOwner, readAccountLedger } from "../src/usage/owner";

const NOW = 1_800_000_000;
const account = (over: Partial<AccountCfg> = {}): AccountCfg => ({
  name: "claude-code", model: null, kind: "claude", source: "default", home: null, orcaAccount: null,
  usage: "quota", usageSource: "native", quotaSource: null, provider: null, weeklyUsd: null, weeklyTokens: null,
  cooldownS: 21600, allowPaid: false, ...over,
});
/** Sign a synthetic login in to a Claude config folder the way Claude Code records it. */
function signIn(ctx: Ctx, folder: string, login: { accountUuid?: unknown; organizationUuid?: unknown } | null) {
  mkdirSync(folder, { recursive: true });
  const file = folder === join(ctx.home, ".claude") ? join(ctx.home, ".claude.json") : join(folder, ".claude.json");
  writeFileSync(file, JSON.stringify(login ? { oauthAccount: { ...login, emailAddress: "person@example.test" }, other: 1 } : { other: 1 }));
}
const LOGIN_A = { accountUuid: "acct-aaaa", organizationUuid: "org-aaaa" };
const LOGIN_B = { accountUuid: "acct-bbbb", organizationUuid: "org-bbbb" };
const weekly = (usedPct: number) => ({ name: "weekly", usedPct, resetsAt: NOW + 86400, lengthS: 604800, paced: true });

test("two folders with different logins have different owners; the same login has one", () => {
  const ctx = fakeCtx({ now: NOW });
  const base = join(ctx.home, ".claude"), second = join(ctx.home, "profiles", "x"), third = join(ctx.home, "profiles", "y");
  signIn(ctx, base, LOGIN_A); signIn(ctx, second, LOGIN_B); signIn(ctx, third, LOGIN_A);
  const a = claudeLoginOwner(ctx, base), b = claudeLoginOwner(ctx, second), c = claudeLoginOwner(ctx, third);
  expect(a).toMatchObject({ kind: "login" });
  expect(a!.id).toMatch(/^[0-9a-f]{32}$/);
  expect(b!.id).not.toBe(a!.id);
  expect(c).toEqual(a);
  expect(claudeLoginOwner(ctx, "~/.claude")).toEqual(a);
});

test("the owner id reveals neither id, and an organisation change is a different owner", () => {
  const ctx = fakeCtx({ now: NOW });
  signIn(ctx, join(ctx.home, ".claude"), LOGIN_A);
  const id = claudeLoginOwner(ctx, join(ctx.home, ".claude"))!.id;
  expect(id).not.toContain("aaaa");
  signIn(ctx, join(ctx.home, ".claude"), { ...LOGIN_A, organizationUuid: "org-other" });
  expect(claudeLoginOwner(ctx, join(ctx.home, ".claude"))!.id).not.toBe(id);
});

test("a folder with no usable login has no owner", () => {
  const ctx = fakeCtx({ now: NOW });
  const folder = join(ctx.home, "profiles", "x");
  expect(claudeLoginOwner(ctx, folder)).toBeNull();
  signIn(ctx, folder, null);
  expect(claudeLoginOwner(ctx, folder)).toBeNull();
  signIn(ctx, folder, { accountUuid: "acct-aaaa" });
  expect(claudeLoginOwner(ctx, folder)).toBeNull();
  signIn(ctx, folder, { accountUuid: 7, organizationUuid: "org" });
  expect(claudeLoginOwner(ctx, folder)).toBeNull();
  writeFileSync(join(folder, ".claude.json"), "{not json");
  expect(claudeLoginOwner(ctx, folder)).toBeNull();
});

test("an account reads its own login's file and never another login's", () => {
  const ctx = fakeCtx({ now: NOW });
  const second = join(ctx.home, "profiles", "x");
  signIn(ctx, join(ctx.home, ".claude"), LOGIN_A); signIn(ctx, second, LOGIN_B);
  const main = account(), other = account({ name: "claude1", source: "pacer", home: second });
  writeLedger(ctx, "claude", claudeLoginOwner(ctx, second)!, { capturedAt: NOW - 5, source: "status-line", windows: [weekly(97)] });
  expect(readAccountLedger(ctx, main)).toEqual({ windows: [], capturedAt: null, stale: false });
  expect(readAccountLedger(ctx, other)).toMatchObject({ capturedAt: NOW - 5, source: "status-line", stale: false, windows: [{ usedPct: 97 }] });
  writeLedger(ctx, "claude", claudeLoginOwner(ctx, join(ctx.home, ".claude"))!, { capturedAt: NOW - 9, source: "status-line", windows: [weekly(29)] });
  expect(readAccountLedger(ctx, main).windows[0].usedPct).toBe(29);
  expect(readAccountLedger(ctx, other).windows[0].usedPct).toBe(97);
});

test("two accounts on the same login share one reading", () => {
  const ctx = fakeCtx({ now: NOW });
  const second = join(ctx.home, "profiles", "x");
  signIn(ctx, join(ctx.home, ".claude"), LOGIN_A); signIn(ctx, second, LOGIN_A);
  writeLedger(ctx, "claude", claudeLoginOwner(ctx, second)!, { capturedAt: NOW - 5, source: "status-line", windows: [weekly(41)] });
  expect(readAccountLedger(ctx, account()).windows[0].usedPct).toBe(41);
  expect(readAccountLedger(ctx, account({ name: "claude1", source: "pacer", home: second })).windows[0].usedPct).toBe(41);
});

test("a folder that is signed out shows no reading, not its previous login's", () => {
  const ctx = fakeCtx({ now: NOW });
  const folder = join(ctx.home, ".claude");
  signIn(ctx, folder, LOGIN_A);
  writeLedger(ctx, "claude", claudeLoginOwner(ctx, folder)!, { capturedAt: NOW - 5, source: "status-line", windows: [weekly(41)] });
  signIn(ctx, folder, null);
  expect(readAccountLedger(ctx, account())).toEqual({ windows: [], capturedAt: null, stale: false });
  signIn(ctx, folder, LOGIN_B);
  expect(readAccountLedger(ctx, account())).toEqual({ windows: [], capturedAt: null, stale: false });
});

test("a folder with no recorded login owns its own reading and shares it with no other folder", () => {
  const ctx = fakeCtx({ now: NOW });
  const base = join(ctx.home, ".claude"), second = join(ctx.home, "profiles", "x");
  mkdirSync(base, { recursive: true }); mkdirSync(second, { recursive: true });
  const own = claudeOwner(ctx, base);
  expect(own.kind).toBe("folder");
  expect(claudeOwner(ctx, second).id).not.toBe(own.id);
  expect(own.id).toMatch(/^[0-9a-f]{32}$/);
  writeLedger(ctx, "claude", own, { capturedAt: NOW - 5, source: "status-line", windows: [weekly(33)] });
  expect(readAccountLedger(ctx, account()).windows[0].usedPct).toBe(33);
  expect(readAccountLedger(ctx, account({ name: "claude1", source: "pacer", home: second })).windows).toEqual([]);
  signIn(ctx, base, LOGIN_A);
  expect(claudeOwner(ctx, base)).toEqual(claudeLoginOwner(ctx, base)!);
});

test("a Codex account uses the newest of its local and host folders", () => {
  const ctx = fakeCtx({ now: NOW });
  const codex = account({ name: "codex", kind: "codex" });
  const hosts: Record<string, HostCfg> = { box: { alias: "box", ssh: "box", repos: {}, maxTasks: 1, accounts: { codex: { home: "/srv/codex" } } } };
  const owners = accountOwners(ctx, codex, hosts);
  expect(owners.map(o => [o.agent, o.owner.kind, o.host])).toEqual([["codex", "folder", null], ["codex", "folder", "box"]]);
  expect(owners[1].owner).toEqual(codexFolderOwner("box", "/srv/codex"));
  // A host that declares no folder for the account uses Codex's own default there.
  expect(accountOwners(ctx, codex, { bare: { alias: "bare", ssh: "bare", repos: {}, maxTasks: 1, accounts: {} } })[1].owner)
    .toEqual(codexFolderOwner("bare", "~/.codex"));
  expect(owners[0].owner.id).not.toBe(owners[1].owner.id);
  writeLedger(ctx, "codex", owners[0].owner, { capturedAt: NOW - 50, source: "session-log", windows: [weekly(10)] });
  writeLedger(ctx, "codex", owners[1].owner, { capturedAt: NOW - 20, source: "session-log", windows: [weekly(60)] });
  expect(readAccountLedger(ctx, codex, hosts)).toMatchObject({ capturedAt: NOW - 20, remoteHost: "box", windows: [{ usedPct: 60 }] });
  expect(readAccountLedger(ctx, codex)).toMatchObject({ capturedAt: NOW - 50, windows: [{ usedPct: 10 }] });
  expect(readAccountLedger(ctx, codex).remoteHost).toBeUndefined();
});

test("endpoints own their reading by account; reactive and unmetered accounts have none", () => {
  const ctx = fakeCtx({ now: NOW });
  const metered = account({ name: "tse", kind: "endpoint", source: "opencode", usage: "metered", usageSource: "metered" });
  const [own] = accountOwners(ctx, metered);
  expect(own).toMatchObject({ agent: "endpoint", owner: { kind: "account" }, host: null });
  writeLedger(ctx, "endpoint", own.owner, { capturedAt: NOW - 3, source: "metered", windows: [], spendUsd: 1.5 });
  expect(readAccountLedger(ctx, metered)).toEqual({ windows: [], capturedAt: NOW - 3, stale: false, source: "metered", spendUsd: 1.5 });
  const cursor = account({ name: "cursor", kind: "cursor", usage: "reactive", usageSource: "reactive" });
  expect(accountOwners(ctx, cursor)).toEqual([]);
  expect(readAccountLedger(ctx, cursor)).toEqual({ windows: [], capturedAt: null, stale: false, source: "reactive" });
  const local = account({ name: "local", kind: "endpoint", usage: "unmetered", usageSource: "unmetered" });
  expect(readAccountLedger(ctx, local)).toEqual({ windows: [], capturedAt: null, stale: false, source: "unmetered" });
});

test("a session that names the home default folder reads the login recorded inside it", () => {
  const ctx = fakeCtx({ now: NOW });
  const base = join(ctx.home, ".claude");
  signIn(ctx, base, LOGIN_A); // beside the folder: what Claude Code reads when the variable is unset
  writeFileSync(join(base, ".claude.json"), JSON.stringify({ oauthAccount: LOGIN_B })); // inside: what it reads when the variable names the folder
  const unset = claudeSessionOwner({ ...ctx, env: { ...ctx.env, CLAUDE_CONFIG_DIR: undefined } });
  const named = claudeSessionOwner({ ...ctx, env: { ...ctx.env, CLAUDE_CONFIG_DIR: base } });
  expect(unset).toEqual(claudeLoginOwner(ctx, base)!);
  expect(named).toEqual(claudeLoginOwner(ctx, base, true)!);
  expect(named.id).not.toBe(unset.id);
});

test("a session started with a token in its environment owns its reading alone", () => {
  const ctx = fakeCtx({ now: NOW });
  const base = join(ctx.home, ".claude");
  signIn(ctx, base, LOGIN_A);
  for (const key of ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_AUTH_TOKEN"]) {
    const owner = claudeSessionOwner({ ...ctx, env: { ...ctx.env, [key]: "synthetic-token" } });
    expect(owner.kind).toBe("folder");
    expect(owner.id).not.toBe(claudeLoginOwner(ctx, base)!.id);
    expect(owner.id).not.toBe(claudeOwner({ home: join(ctx.home, "nobody") }, base).id);
    expect(accountOwners(ctx, account()).map(o => o.owner.id)).not.toContain(owner.id);
    expect(owner.id).not.toContain("synthetic");
  }
});

test("an account pacer names the folder for is owned by the login recorded inside that folder", () => {
  const ctx = fakeCtx({ now: NOW });
  const base = join(ctx.home, ".claude");
  signIn(ctx, base, LOGIN_A); // beside the folder
  writeFileSync(join(base, ".claude.json"), JSON.stringify({ oauthAccount: LOGIN_B })); // inside it
  // The default account on the home default folder: Claude Code runs with the variable unset.
  expect(claudeAccountOwner(ctx, account())).toEqual(claudeLoginOwner(ctx, base)!);
  // A named account whose home is that same folder: pacer sets the variable.
  expect(claudeAccountOwner(ctx, account({ name: "claude1", source: "pacer", home: "~/.claude" }))).toEqual(claudeLoginOwner(ctx, base, true)!);
  // The default account when the login profile names the folder.
  mkdirSync(join(ctx.pacerHome, "state"), { recursive: true });
  writeFileSync(join(ctx.pacerHome, "state", "default-account-folders.json"), JSON.stringify({ claude: base }));
  expect(claudeAccountOwner(ctx, account())).toEqual(claudeLoginOwner(ctx, base, true)!);
});

test("the login ids are picked out of the login object only, however the file is laid out", () => {
  const ctx = fakeCtx({ now: NOW });
  const folder = join(ctx.home, "profiles", "layout");
  mkdirSync(folder, { recursive: true });
  const file = join(folder, ".claude.json");
  const compact = { oauthAccount: { ...LOGIN_A }, other: 1 };
  writeFileSync(file, JSON.stringify(compact));
  const expected = claudeLoginOwner(ctx, folder)!;
  // Pretty-printed, with nested objects and braces inside strings before the ids.
  writeFileSync(file, JSON.stringify({ first: "}{", oauthAccount: { flags: { a: { b: "}" } }, displayName: "x } y", ...LOGIN_A }, later: { accountUuid: "acct-zzzz", organizationUuid: "org-zzzz" } }, null, 2));
  expect(claudeLoginOwner(ctx, folder)).toEqual(expected);
  // Ids outside the login object are not the login.
  writeFileSync(file, JSON.stringify({ cache: LOGIN_A, oauthAccount: { displayName: "x" } }));
  expect(claudeLoginOwner(ctx, folder)).toBeNull();
  writeFileSync(file, JSON.stringify({ cache: LOGIN_A, oauthAccount: null }));
  expect(claudeLoginOwner(ctx, folder)).toBeNull();
  writeFileSync(file, '{"oauthAccount": {"accountUuid": "acct-aaaa"');
  expect(claudeLoginOwner(ctx, folder)).toBeNull();
  // Only the top-level login counts: an earlier nested copy, a value that equals the key and an escaped quote next to a brace do not confuse it.
  writeFileSync(file, JSON.stringify({ cache: { oauthAccount: LOGIN_B }, note: "oauthAccount", tricky: 'a"}{', list: [{ oauthAccount: LOGIN_B }], oauthAccount: LOGIN_A }));
  expect(claudeLoginOwner(ctx, folder)).toEqual(expected);
  writeFileSync(file, JSON.stringify({ cache: { oauthAccount: LOGIN_B } }));
  expect(claudeLoginOwner(ctx, folder)).toBeNull();
  writeFileSync(file, `{"oauthAccount": ${JSON.stringify(LOGIN_B)}, "oauthAccount": null}`);
  expect(claudeLoginOwner(ctx, folder)).toBeNull();
  // A repeated top-level key resolves to the last one, as a JSON parser does.
  writeFileSync(file, `{"oauthAccount": ${JSON.stringify(LOGIN_B)}, "oauthAccount": ${JSON.stringify(LOGIN_A)}}`);
  expect(claudeLoginOwner(ctx, folder)).toEqual(expected);
});
