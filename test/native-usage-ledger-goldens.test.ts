import { afterAll, expect, test } from "bun:test";
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";
import { cleanupTestTmp, fakeCtx, tmpDir } from "./helpers";
import type { Ctx } from "../src/types";
import { listLedgerOwners, readLedger, sweepLedgerTmps, writeLedger, type LedgerAgent } from "../src/usage/ledger";
import { accountOwners, claudeAccountOwner, claudeLoginOwner, claudeOwner, claudeSessionOwner, codexFolderOwner, readAccountLedger } from "../src/usage/owner";
import { ledgerOwnersInHome, pruneLedger, removeLegacyUsageStore, unlinkedLedgerOwners } from "../src/usage/ledger-lifecycle";
import { claudeWindows } from "../src/usage/claude";

// The Rust pacer-usage-ledger crate replays these recordings (crates/usage-ledger/tests/goldens.rs):
// the ledger file bytes, the owner ids, the account's ledger reading and the lifecycle rules.
// Re-record with UPDATE_M3_GOLDENS=1 after changing the TypeScript; a plain run must stay green
// against the committed fixture.

const FIXTURE = join(import.meta.dir, "fixtures", "m3", "status", "usage-ledger.json");
/** A home that never exists: paths hashed into folder owner ids stay the same on every machine. */
const GOLDEN_HOME = "/home/golden";
const NOW = 1_800_000_000;

afterAll(cleanupTestTmp);

type Case = { name: string; input: unknown; expected: unknown };
const cases: Case[] = [];

function ctxAt(pacerHome: string, over: Partial<Ctx> = {}): Ctx {
  return fakeCtx({ home: GOLDEN_HOME, pacerHome, now: NOW, ...over });
}

/** Every file under the pacer home, by relative path, with its text. */
function tree(root: string): Record<string, string> {
  const out: Record<string, string> = {};
  const walk = (dir: string) => {
    for (const name of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, name.name);
      if (name.isDirectory()) walk(path); else out[relative(root, path)] = readFileSync(path, "utf8");
    }
  };
  if (existsSync(root)) walk(root);
  return Object.fromEntries(Object.entries(out).sort(([a], [b]) => a.localeCompare(b)));
}

const win = (name: string, usedPct: number | null, over: Record<string, unknown> = {}) =>
  ({ name, usedPct, resetsAt: NOW + 3 * 86400, lengthS: name === "5h" ? 18000 : 604800, paced: name !== "5h", ...over });
const A = "a".repeat(32), B = "b".repeat(32), C = "c".repeat(32);

// 1. The ledger file: every write outcome and the bytes left behind.
type Step = { now: number; agent: LedgerAgent; owner: { kind: "login" | "folder" | "account"; id: string }; reading: unknown; asked?: boolean; readOnly?: boolean };
function ledgerCase(name: string, files: Record<string, string>, steps: Step[]): void {
  const input = { files, steps };
  const pacerHome = join(tmpDir(), ".pacer");
  for (const [rel, text] of Object.entries(files)) {
    mkdirSync(join(pacerHome, rel, ".."), { recursive: true });
    writeFileSync(join(pacerHome, rel), text);
  }
  const results = steps.map(step => {
    const ctx = ctxAt(pacerHome, { now: step.now, ...(step.readOnly ? { readOnly: true } : {}) });
    const result = writeLedger(ctx, step.agent, step.owner, step.reading as any, step.asked ?? false);
    const stored = readLedger(ctx, step.agent, step.owner.id);
    return { result, stored };
  });
  cases.push({ name: `ledger:${name}`, input, expected: { results, files: tree(pacerHome) } });
}

test("ledger goldens match the TypeScript usage ledger", () => {
  const login = { kind: "login" as const, id: A };
  const claude = (now: number, windows: unknown[], extra: Record<string, unknown> = {}): Step =>
    ({ now, agent: "claude", owner: login, reading: { capturedAt: now, source: "status-line", windows, ...extra } });
  ledgerCase("first-write", {}, [claude(NOW, [win("weekly", 40), win("5h", 10)])]);
  ledgerCase("newest-wins", {}, [claude(NOW, [win("weekly", 40)]), { ...claude(NOW + 100, [win("weekly", 41)]) }, claude(NOW + 50, [win("weekly", 99)])]);
  ledgerCase("identical-reading-is-not-rewritten-for-thirty-seconds", {}, [
    claude(NOW, [win("weekly", 40)]), claude(NOW + 10, [win("weekly", 40)]),
    claude(NOW + 40, [win("weekly", 40)]), { ...claude(NOW + 45, [win("weekly", 40)]), asked: true }]);
  ledgerCase("omitted-window-is-carried-while-fresh", {}, [
    claude(NOW, [win("weekly", 40), win("5h", 10)]),
    claude(NOW + 600, [win("weekly", 41)]),
    claude(NOW + 600 + 7300, [win("weekly", 42)])]);
  ledgerCase("exhausted-window-is-carried-until-it-resets", {}, [
    claude(NOW, [win("weekly", 40), win("5h", 99, { resetsAt: NOW + 5000 })]),
    claude(NOW + 9000, [win("weekly", 41)]),
    claude(NOW + 20000, [win("weekly", 42)])]);
  ledgerCase("duplicate-names-keep-the-last", {}, [claude(NOW, [win("weekly", 10), win("5h", 5), win("weekly", 20)])]);
  ledgerCase("spend-and-metered-source", {}, [{ now: NOW, agent: "endpoint", owner: { kind: "account", id: B },
    reading: { capturedAt: NOW - 5, source: "metered", windows: [win("weekly", 12.5)], spendUsd: 3.25 } }]);
  ledgerCase("rejected-inputs", {}, [
    { ...claude(NOW, [win("weekly", 40)]), reading: { capturedAt: NOW + 1, source: "status-line", windows: [win("weekly", 40)] } },
    { ...claude(NOW, [win("weekly", 40)]), reading: { capturedAt: NOW, source: "nonsense", windows: [] } },
    { ...claude(NOW, [win("weekly", 40)]), reading: { capturedAt: NOW, source: "status-line", windows: [win("weekly", -1)] } },
    { ...claude(NOW, [win("weekly", 40)]), reading: { capturedAt: NOW, source: "status-line", windows: [{ name: "", usedPct: 1, resetsAt: null, lengthS: 1, paced: true }] } },
    { ...claude(NOW, [win("weekly", 40)]), reading: { capturedAt: NOW, source: "status-line", windows: [], spendUsd: -1 } },
    { ...claude(NOW, [win("weekly", 40)]), owner: { kind: "login", id: "Bad Id" } },
  ]);
  ledgerCase("null-figures-and-no-reset", {}, [claude(NOW, [win("weekly", null, { resetsAt: null })])]);
  ledgerCase("read-only-files-nothing", {}, [{ ...claude(NOW, [win("weekly", 40)]), readOnly: true }]);
  ledgerCase("a-newer-schema-is-left-alone", { [`usage/claude/${A}.json`]: JSON.stringify({ schema: 2, agent: "claude" }) }, [claude(NOW, [win("weekly", 40)])]);
  ledgerCase("a-damaged-file-is-replaced", { [`usage/claude/${A}.json`]: "{not json" }, [claude(NOW, [win("weekly", 40)])]);
  ledgerCase("a-window-time-from-an-old-file-survives", {
    [`usage/claude/${A}.json`]: JSON.stringify({ schema: 1, agent: "claude", owner: { kind: "login", id: A }, capturedAt: NOW - 100, source: "status-line",
      windows: [win("weekly", 30), win("5h", 20, { capturedAt: NOW - 400 })], spendUsd: null }),
  }, [claude(NOW, [win("weekly", 31)])]);
  ledgerCase("agents-and-owners-are-separate-files", {}, [
    claude(NOW, [win("weekly", 1)]),
    { ...claude(NOW, [win("weekly", 2)]), owner: { kind: "folder", id: B } },
    { ...claude(NOW, [win("weekly", 3)]), agent: "codex", reading: { capturedAt: NOW, source: "session-log", windows: [win("weekly", 3)] } }]);
  expectRecorded();
});

// 2. Owners that need files on disk (the login recorded in a Claude config folder).
test("owner goldens match the TypeScript owner rules", () => {
  const login = (accountUuid: unknown, organizationUuid: unknown, extra: Record<string, unknown> = {}) =>
    JSON.stringify({ firstStartTime: "x", oauthAccount: { accountUuid, organizationUuid, emailAddress: "p@example.test", ...extra }, other: 1 });
  const cases2: { name: string; files: Record<string, string>; folder: string; named: boolean }[] = [
    { name: "plain-login", files: { "work/.claude.json": login("acct-1", "org-1") }, folder: "work", named: true },
    { name: "same-login-in-another-folder", files: { "other/.claude.json": login("acct-1", "org-1") }, folder: "other", named: true },
    { name: "other-organisation", files: { "work/.claude.json": login("acct-1", "org-2") }, folder: "work", named: true },
    { name: "home-default-folder-reads-the-file-beside-it", files: { ".claude.json": login("acct-9", "org-9") }, folder: ".claude", named: false },
    { name: "home-default-folder-named-reads-inside", files: { ".claude/.claude.json": login("acct-8", "org-8") }, folder: ".claude", named: true },
    { name: "tilde-folder", files: { ".claude.json": login("acct-9", "org-9") }, folder: "~/.claude", named: false },
    { name: "no-file", files: {}, folder: "work", named: true },
    { name: "no-login", files: { "work/.claude.json": JSON.stringify({ other: 1 }) }, folder: "work", named: true },
    { name: "no-organisation", files: { "work/.claude.json": JSON.stringify({ oauthAccount: { accountUuid: "a" } }) }, folder: "work", named: true },
    { name: "non-string-id", files: { "work/.claude.json": login(7, "org") }, folder: "work", named: true },
    { name: "not-json-still-scanned", files: { "work/.claude.json": '{"oauthAccount":{"accountUuid":"acct-x","organizationUuid":"org-x"} trailing garbage' }, folder: "work", named: true },
    { name: "login-is-null-after-sign-out", files: { "work/.claude.json": '{"oauthAccount":{"accountUuid":"a","organizationUuid":"o"},"oauthAccount":null}' }, folder: "work", named: true },
    { name: "last-login-wins", files: { "work/.claude.json": '{"oauthAccount":{"accountUuid":"a1","organizationUuid":"o1"},"oauthAccount":{"accountUuid":"a2","organizationUuid":"o2"}}' }, folder: "work", named: true },
    { name: "nested-key-is-not-the-login", files: { "work/.claude.json": '{"projects":{"oauthAccount":{"accountUuid":"bad","organizationUuid":"bad"}}}' }, folder: "work", named: true },
    { name: "braces-in-strings", files: { "work/.claude.json": '{"note":"} { \\" oauthAccount","oauthAccount":{"x":"}","accountUuid":"acct-b","organizationUuid":"org-b"}}' }, folder: "work", named: true },
    { name: "spaced-colon", files: { "work/.claude.json": '{"oauthAccount"  \n :  {"accountUuid":"acct-s","organizationUuid":"org-s"}}' }, folder: "work", named: true },
    { name: "id-at-the-length-limit", files: { "work/.claude.json": login("x".repeat(200), "org") }, folder: "work", named: true },
    { name: "id-over-the-length-limit", files: { "work/.claude.json": login("x".repeat(201), "org") }, folder: "work", named: true },
    { name: "escaped-quote-in-id-is-refused", files: { "work/.claude.json": '{"oauthAccount":{"accountUuid":"a\\"b","organizationUuid":"o"}}' }, folder: "work", named: true },
    { name: "array-login-is-no-login", files: { "work/.claude.json": '{"oauthAccount":[{"accountUuid":"a","organizationUuid":"o"}]}' }, folder: "work", named: true },
  ];
  for (const c of cases2) {
    const home = tmpDir();
    for (const [rel, text] of Object.entries(c.files)) { mkdirSync(join(home, rel, ".."), { recursive: true }); writeFileSync(join(home, rel), text); }
    const ctx = fakeCtx({ home, pacerHome: join(home, ".pacer"), now: NOW });
    const folder = c.folder.startsWith("~") ? c.folder : join(home, c.folder);
    // Login owners carry no path in their id; a folder owner does, so only the kind is recorded for it.
    const owner = claudeOwner(ctx, folder, c.named);
    cases.push({ name: `owner:${c.name}`, input: c, expected: { login: claudeLoginOwner(ctx, folder, c.named),
      kind: owner.kind, id: owner.kind === "login" ? owner.id : null } });
  }
  expectRecorded();
});

// 3. Owners that read no file: ids built from fixed paths and names.
test("owner id goldens match the TypeScript owner rules", () => {
  const ctx = ctxAt(join(tmpDir(), ".pacer"), { env: { CLAUDE_CONFIG_DIR: undefined as any } });
  const account = (over: Record<string, unknown>) => ({ name: "acct", model: null, kind: "claude", source: "default", home: null, orcaAccount: null,
    usage: "quota", usageSource: "native", quotaSource: null, provider: null, weeklyUsd: null, weeklyTokens: null, cooldownS: 21600, allowPaid: false, ...over });
  const hosts = { zeta: { alias: "zeta", ssh: "z", accounts: { acct: { home: "/srv/codex" } } }, Alpha: { alias: "Alpha", ssh: "a", accounts: {} }, beta: { alias: "beta", ssh: "b", accounts: {} } };
  const named: Record<string, unknown> = {
    folderOwnerHome: claudeOwner(ctx, `${GOLDEN_HOME}/.claude`, false),
    folderOwnerTilde: claudeOwner(ctx, "~/.claude", false),
    folderOwnerRelative: claudeOwner(ctx, `${GOLDEN_HOME}/a/../b/./c/`, true),
    codexLocal: codexFolderOwner(null, `${GOLDEN_HOME}/.codex`),
    codexHost: codexFolderOwner("box", "~/.codex"),
  };
  const accounts: Record<string, any> = {
    claudeDefault: account({}),
    claudeHomeFolder: account({ source: "home", home: "~/profiles/work" }),
    claudeReactive: account({ usage: "reactive" }),
    codexDefault: account({ kind: "codex" }),
    codexHome: account({ kind: "codex", source: "home", home: "/srv/codex-a" }),
    codexOrcaMissing: account({ kind: "codex", source: "orca", orcaAccount: "nobody" }),
    endpointMetered: account({ kind: "endpoint", usage: "metered", weeklyUsd: 20, weeklyTokens: null }),
    endpointMeteredTokens: account({ kind: "endpoint", usage: "metered", weeklyUsd: null, weeklyTokens: 5000000 }),
    endpointQuota: account({ kind: "endpoint", usage: "quota", quotaSource: "arkcli" }),
    endpointReactive: account({ kind: "endpoint", usage: "reactive" }),
    cursor: account({ kind: "cursor", usage: "reactive" }),
  };
  const owners = Object.fromEntries(Object.entries(accounts).map(([key, a]) => [key, accountOwners(ctx, a, key.startsWith("codex") ? hosts as any : {})]));
  const sessions = {
    unset: claudeSessionOwner(ctx),
    named: claudeSessionOwner(fakeCtx({ ...ctx, env: { CLAUDE_CONFIG_DIR: `${GOLDEN_HOME}/profiles/work` } })),
    token: claudeSessionOwner(fakeCtx({ ...ctx, env: { CLAUDE_CODE_OAUTH_TOKEN: "t" } })),
    tokenNamed: claudeSessionOwner(fakeCtx({ ...ctx, env: { CLAUDE_CONFIG_DIR: `${GOLDEN_HOME}/profiles/work`, ANTHROPIC_AUTH_TOKEN: "t" } })),
    accountOwner: claudeAccountOwner(ctx, accounts.claudeHomeFolder),
  };
  cases.push({ name: "owner-ids", input: { accounts, hosts }, expected: { named, owners, sessions } });
  expectRecorded();
});

// 4. The account's reading read back from the ledger.
test("account reading goldens match the TypeScript readAccountLedger", () => {
  const codex = { name: "codex", model: null, kind: "codex", source: "home", home: "/srv/codex-a", orcaAccount: null, usage: "quota", usageSource: "native",
    quotaSource: null, provider: null, weeklyUsd: null, weeklyTokens: null, cooldownS: 21600, allowPaid: false };
  const hosts = { box: { alias: "box", ssh: "box", accounts: {} }, lab: { alias: "lab", ssh: "lab", accounts: { codex: { home: "/srv/lab-codex" } } } };
  const endpoint = { ...codex, name: "ep", kind: "endpoint", home: null, usage: "metered", weeklyUsd: 10 };
  const run = (name: string, account: any, writes: { host: string | null; now: number; windows: unknown[]; spendUsd?: number; source?: string }[], now = NOW, hostsIn: any = hosts) => {
    const pacerHome = join(tmpDir(), ".pacer");
    const ctx = ctxAt(pacerHome, { now });
    for (const w of writes) {
      const own = accountOwners(ctx, account, hostsIn).find(o => o.host === w.host)!;
      writeLedger({ ...ctx, now: w.now }, own.agent, own.owner, { capturedAt: w.now, source: (w.source ?? "session-log") as any, windows: w.windows as any,
        ...(w.spendUsd !== undefined ? { spendUsd: w.spendUsd } : {}) });
    }
    cases.push({ name: `read:${name}`, input: { account, hosts: hostsIn, writes, now }, expected: readAccountLedger(ctx, account, hostsIn) });
  };
  run("empty", codex, []);
  run("local-only", codex, [{ host: null, now: NOW - 100, windows: [win("weekly", 30), win("5h", 5)] }]);
  run("newest-of-local-and-host-wins", codex, [{ host: null, now: NOW - 500, windows: [win("weekly", 30)] }, { host: "box", now: NOW - 100, windows: [win("weekly", 31)] }]);
  run("carried-windows-are-alternatives", codex, [{ host: null, now: NOW - 1000, windows: [win("weekly", 30), win("5h", 5)] }, { host: null, now: NOW - 100, windows: [win("weekly", 31)] }]);
  run("future-reading-is-ignored", codex, [{ host: null, now: NOW - 100, windows: [win("weekly", 30)] }], NOW - 200);
  run("remote-host-reading", codex, [{ host: "lab", now: NOW - 100, windows: [win("weekly", 40)] }]);
  run("metered-spend", endpoint, [{ host: null, now: NOW - 100, windows: [win("weekly", 12)], spendUsd: 1.5, source: "metered" }]);
  run("reactive-account-has-no-reading", { ...codex, usage: "reactive" }, []);
  run("unmetered-account-has-no-reading", { ...codex, usage: "unmetered" }, []);
  expectRecorded();
});

// 5. Lifecycle: prune, legacy removal, unlinked owners, temp sweep.
test("lifecycle goldens match the TypeScript ledger lifecycle", () => {
  const strategy = (accounts: string) => `planner: codex\naccounts:\n${accounts}\nrunners:\n  codex: {}\nrouting:\n  - default: [codex]\n`;
  const DAY = 86400;
  const pacerHome = join(tmpDir(), ".pacer");
  mkdirSync(join(pacerHome, "strategies"), { recursive: true });
  writeFileSync(join(pacerHome, "strategy.yaml"), strategy(`  codex: {kind: codex}\n  a: {kind: codex, home: /srv/codex-a}`));
  writeFileSync(join(pacerHome, "strategies", "spare.yaml"), strategy(`  codex: {kind: codex}\n  spare: {kind: codex, home: /srv/codex-spare}`));
  writeFileSync(join(pacerHome, "strategies", "broken.yaml"), "{not a strategy");
  const ctx = ctxAt(pacerHome, { now: NOW });
  const w = [win("weekly", 10)];
  const ownerA = codexFolderOwner(null, "/srv/codex-a"), spare = codexFolderOwner(null, "/srv/codex-spare");
  const orphanOld = { kind: "folder" as const, id: "1".repeat(32) }, orphanFresh = { kind: "folder" as const, id: "2".repeat(32) };
  writeLedger({ ...ctx, now: NOW - 30 * DAY }, "codex", ownerA, { capturedAt: NOW - 30 * DAY, source: "session-log", windows: w as any });
  writeLedger({ ...ctx, now: NOW - 30 * DAY }, "codex", spare, { capturedAt: NOW - 30 * DAY, source: "session-log", windows: w as any });
  writeLedger({ ...ctx, now: NOW - 30 * DAY }, "codex", orphanOld, { capturedAt: NOW - 30 * DAY, source: "session-log", windows: w as any });
  writeLedger({ ...ctx, now: NOW - 3 * DAY }, "codex", orphanFresh, { capturedAt: NOW - 3 * DAY, source: "session-log", windows: w as any });
  writeLedger({ ...ctx, now: NOW - 3 * DAY }, "claude", orphanFresh, { capturedAt: NOW - 3 * DAY, source: "status-line", windows: w as any });
  mkdirSync(join(pacerHome, "usage", "codex"), { recursive: true });
  writeFileSync(join(pacerHome, "usage", "codex", `${"3".repeat(32)}.json`), "{broken");
  writeFileSync(join(pacerHome, "usage", "codex", "not-an-owner.txt"), "x");
  const keep = [...ledgerOwnersInHome(ctx)].sort();
  const unlinked = unlinkedLedgerOwners(ctx);
  const dry = pruneLedger({ ...ctx, readOnly: true });
  const removed = pruneLedger(ctx);
  cases.push({ name: "lifecycle:prune", input: { now: NOW }, expected: { keep, unlinked, dry, removed, owners: { codex: listLedgerOwners(ctx, "codex"), claude: listLedgerOwners(ctx, "claude") } } });

  const legacy = join(tmpDir(), ".pacer");
  const cache = join(legacy, "cache");
  mkdirSync(join(cache, "remote-usage"), { recursive: true });
  mkdirSync(join(legacy, "state", "usage"), { recursive: true });
  const old = ["claude-rate-limits.json", "claude-rate-limits.work.json", "claude-rate-limits.a%20b.json", join("remote-usage", "codex.json")];
  const kept = ["arkcli-usage-plan.json", "claude-rate-limits.json.9.tmp", "claude-rate-limits-notes.txt", "claude-rate-limits..json"];
  for (const name of [...old, ...kept]) writeFileSync(join(cache, name), "{}");
  writeFileSync(join(legacy, "state", "usage", "x.json"), "{}");
  removeLegacyUsageStore(ctxAt(legacy, { readOnly: true }));
  const afterReadOnly = tree(legacy);
  removeLegacyUsageStore(ctxAt(legacy));
  cases.push({ name: "lifecycle:legacy", input: { files: [...old, ...kept] }, expected: { afterReadOnly: Object.keys(afterReadOnly), after: Object.keys(tree(legacy)) } });

  const sweep = join(tmpDir(), ".pacer");
  mkdirSync(join(sweep, "usage", "claude"), { recursive: true });
  writeFileSync(join(sweep, "usage", "claude", `${A}.json.1.u.tmp`), "{}");
  writeFileSync(join(sweep, "usage", "claude", `${A}.json`), "{}");
  const young = sweepLedgerTmps(ctxAt(sweep), Date.now());
  const later = sweepLedgerTmps(ctxAt(sweep), Date.now() + 2 * 3600 * 1000);
  cases.push({ name: "lifecycle:tmp-sweep", input: {}, expected: { young, later, files: Object.keys(tree(sweep)) } });
  expectRecorded();
});

// 6. Claude Code's own limits object in pacer's window names.
test("claudeWindows goldens match the TypeScript mapping", () => {
  const inputs: Record<string, unknown>[] = [
    { seven_day: { used_percentage: 23, resets_at: 1_900_000_000 }, five_hour: { used_percentage: 4.5, resets_at: "2030-01-01T00:00:00Z" } },
    { seven_day: { used_percentage: -3 } },
    { seven_day: { used_percentage: "12" }, five_hour: "no" },
    { five_hour: { used_percentage: 0, resets_at: 1_900_000_000_000 } },
    { seven_day: { used_percentage: 5, resets_at: "1900000000" } },
    { seven_day: [] },
    {},
  ];
  for (const [i, input] of inputs.entries()) cases.push({ name: `claude-windows:${i}`, input, expected: claudeWindows(input) });
  expectRecorded();
});

/** Compare the cases so far with the committed fixture (or write it with UPDATE_M3_GOLDENS=1). */
const recorded: Case[] = [];
function expectRecorded(): void {
  recorded.push(...cases.splice(0));
  if (process.env.UPDATE_M3_GOLDENS === "1") {
    mkdirSync(join(FIXTURE, ".."), { recursive: true });
    writeFileSync(FIXTURE, JSON.stringify(recorded, null, 2) + "\n");
  }
  const committed = JSON.parse(readFileSync(FIXTURE, "utf8")) as Case[];
  expect(committed.slice(0, recorded.length)).toEqual(JSON.parse(JSON.stringify(recorded)));
}

// Every recorded case is compared above by prefix; here the fixture must hold no more than that.
afterAll(() => {
  const committed = JSON.parse(readFileSync(FIXTURE, "utf8")) as Case[];
  expect(committed.length).toBe(recorded.length);
});
