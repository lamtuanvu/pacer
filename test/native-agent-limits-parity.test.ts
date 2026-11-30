import {afterAll, expect, test} from "bun:test";
import {execFileSync} from "node:child_process";
import {chmodSync, cpSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {dirname, join} from "node:path";
import {callOp} from "../src/api/ops";
import {toApiError} from "../src/api/errors";
import {defaultRun} from "../src/ctx";
import {fakeCtx, withLoginIndicators} from "./helpers";
import {accountEvidenceScope, recordExecutionEvidence} from "../src/core/evidence";
import {loadStrategy} from "../src/config/strategy";
import {computeStatus} from "../src/engine/status";

let binary: string;
function driver() {
  if (!binary) {
    execFileSync("cargo", ["build", "-q", "-p", "pacer-server", "--example", "config_ops_diff", "--locked"]);
    const metadata = JSON.parse(execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1", "--locked"]).toString());
    binary = join(metadata.target_directory, "debug/examples/config_ops_diff");
  }
  return binary;
}
const NOW = 1_700_000_000.5;
const homes: string[] = [];
afterAll(() => { for (const home of homes) rmSync(home, {recursive: true, force: true}); });
const fresh = (prefix: string) => { const home = realpathSync(mkdtempSync(join(tmpdir(), prefix))); homes.push(home); return home; };

type Step = {op: string; params: unknown; env?: Record<string, string>};

function native(steps: Step[], home: string, path = "/usr/bin:/bin", usageReplies?: Record<string, unknown>) {
  const input = steps.map(step => JSON.stringify({op: step.op, params: step.params, home, now: NOW, env: {PATH: path, ...step.env}, usageReplies})).join("\n") + "\n";
  return execFileSync(driver(), [], {input, env: {...process.env, PATH: path}}).toString().trim().split("\n").map(line => JSON.parse(line));
}

/** `which` searches `path` the way the core process searches its own startup `PATH`. */
async function reference(steps: Step[], home: string, path = "/usr/bin:/bin") {
  const replies: unknown[] = [];
  for (const step of steps) {
    const ctx = fakeCtx({pacerHome: home, home, now: NOW, env: {PATH: path, ...step.env}, run: defaultRun, which: bin => Bun.which(bin, {PATH: path})});
    try { replies.push({result: await callOp(ctx, step.op, step.params)}); } catch (error) { replies.push({error: toApiError(error)}); }
  }
  return replies;
}

function fakeAgents(home: string) {
  const bin = join(home, "bin");
  mkdirSync(bin, {recursive: true});
  for (const [name, version] of [["claude", "2.1.0 (Claude Code)"], ["cursor-agent", "2026.01.01"]]) {
    writeFileSync(join(bin, name), `#!/bin/sh\necho '${version}'\n`);
    chmodSync(join(bin, name), 0o755);
  }
  return `${bin}:/usr/bin:/bin`;
}

const detect = (params: unknown = {}, env?: Record<string, string>): Step => ({op: "agent.detect", params, env});

test("native agent.detect answers a fresh detection cache with TypeScript's rows", async () => {
  const home = fresh("native-agent-");
  const path = fakeAgents(home);
  await reference([detect()], home, path);
  expect(readdirSync(join(home, "cache")).filter(name => name.startsWith("agent-detect-"))).toHaveLength(1);
  const steps = [detect(), detect(null), detect({extra: true})];
  const expected = await reference(steps, home, path);
  expect(native(steps, home, path)).toEqual(expected);
  // A different PATH, a host target or an expired entry misses the cache, so the plugin host detects.
  expect(native([detect()], home)).toEqual([{forwarded: true}]);
  expect(native([detect({host: "box"})], home, path)).toEqual([{forwarded: true}]);
  const later = JSON.stringify({op: "agent.detect", params: {}, home, now: NOW + 3600, env: {PATH: path}}) + "\n";
  expect(execFileSync(driver(), [], {input: later, env: {...process.env, PATH: path}}).toString().trim()).toBe('{"forwarded":true}');
}, 600_000);

test("native agent.detect validates params like TypeScript", async () => {
  const home = fresh("native-agent-");
  const steps = [detect([]), detect("x"), detect({host: 1}), detect({host: ""}), detect({host: "x".repeat(129)}), detect({}, {PACER_ENFORCEMENT_TOKEN: "t"})];
  expect(native(steps, home)).toEqual(await reference(steps, home));
}, 600_000);

const refresh = (params: unknown = {}, env?: Record<string, string>): Step => ({op: "limits.refresh", params, env});
const UNSUPPORTED = "planner: cursor\naccounts:\n  cursor: {kind: cursor}\n  \"7\": {kind: endpoint, url: https://example.test/v1, usage: reactive}\n  free: {kind: endpoint, url: https://example.test, usage: unmetered}\nrunners:\n  cursor: {}\n";
// A Codex quota account (fake `codex` reader), an Ark CLI account, a passive
// Claude log account and an unrefreshable cursor account, in strategy order.
const REFRESHABLE = "planner: claude-code\naccounts:\n  codex: {kind: codex, usage: quota, usage_source: native}\n  plan: {kind: endpoint, name: plan, usage: quota, quota_source: arkcli}\n  claude: {kind: claude, usage: quota, usage_source: native}\n  cursor: {kind: cursor, usage: reactive}\nrouting:\n  - default: [claude-code]\n";
const GOLDEN = join(import.meta.dir, "fixtures", "m3", "agent", "limits-refresh.json");

test("native limits.refresh matches TypeScript for accounts without a refresh source", async () => {
  const ts = fresh("native-limits-ts-"), rs = fresh("native-limits-rs-");
  writeFileSync(join(ts, "strategy.yaml"), UNSUPPORTED);
  cpSync(ts, rs, {recursive: true});
  const steps = [
    refresh(), refresh(null), refresh({account: "cursor"}), refresh({account: "7", extra: 1}), refresh({account: "nope"}),
    refresh({account: 1}), refresh({account: ""}), refresh({account: "x".repeat(129)}), refresh([]), refresh({}, {PACER_ENFORCEMENT_TOKEN: "t"}),
  ];
  expect(native(steps, rs)).toEqual(await reference(steps, ts));
}, 600_000);

test("native limits.refresh composes refreshable rows like TypeScript", async () => {
  const ts = fresh("native-limits-ts-"), rs = fresh("native-limits-rs-");
  writeFileSync(join(ts, "strategy.yaml"), REFRESHABLE);
  cpSync(ts, rs, {recursive: true});
  const steps = [
    refresh(), refresh({account: "codex"}), refresh({account: "plan"}), refresh({account: "claude"}),
    refresh({account: "cursor"}), refresh({account: "constructor"}),
  ];
  const expected = await reference(steps, ts);
  const rows = (expected[0] as {result: {accounts: Record<string, unknown>[]}}).result.accounts;
  const usageReplies = Object.fromEntries(rows.map(row => [row.account, row]));
  const golden = {strategy: REFRESHABLE, steps, usageReplies, expected};
  if (process.env.UPDATE_M3_GOLDENS === "1") {
    mkdirSync(dirname(GOLDEN), {recursive: true});
    writeFileSync(GOLDEN, JSON.stringify(golden, null, 2) + "\n");
  } else {
    expect(expected).toEqual(JSON.parse(readFileSync(GOLDEN, "utf8")).expected);
  }
  // B12 owns `refresh_account_usage` parity; these rows are what it returns for
  // each account. The driver feeds them back so this test checks the op's
  // composition: Object.keys order, one row per account and the exact row shape.
  expect(native(steps, rs, "/usr/bin:/bin", usageReplies)).toEqual(expected);
  expect(Object.keys(rows[0])).toEqual(["account", "capability", "outcome", "capturedAt", "source", "error"]);
  expect(rows.map(row => row.account)).toEqual(["codex", "plan", "claude", "cursor"]);
  expect(rows.map(row => row.capability)).toEqual(["provider-command", "provider-command", "passive-log", "unavailable"]);
}, 600_000);

test("native limits.refresh answers prototype names and unloadable strategies natively", async () => {
  const ts = fresh("native-limits-ts-"), rs = fresh("native-limits-rs-");
  writeFileSync(join(ts, "strategy.yaml"), "planner: [\n");
  cpSync(ts, rs, {recursive: true});
  const steps = [refresh(), refresh({account: "constructor"})];
  type ErrorReply = {error?: {code?: string; message?: string}};
  const expected = await reference(steps, ts) as ErrorReply[];
  const actual = native(steps, rs) as ErrorReply[];
  // S0/Q1: Rust keeps its own message for a parser failure, but the code matches.
  expect(actual.map(reply => reply.error?.code)).toEqual(["internal", "internal"]);
  expect(actual[0].error!.message).toContain("load strategy");
  expect(expected.map(reply => reply.error?.code)).toEqual(["internal", "internal"]);
}, 600_000);

// Native limits.check rows quote the account row's legacy fields, so they must match
// TypeScript's record-figure projection. Scenario (h): two account-scope limits — the
// figure quotes the latest end while the binding window is the first EXHAUSTED one.
const CLAUDE = "planner: claude-code\naccounts:\n  claude: {kind: claude}\nrunners:\n  claude-code: {}\nrouting:\n  - default: [claude-code]\n";

test("native limits.check quotes the record's figure for two limits like TypeScript", async () => {
  const seed = fresh("native-limits-seed-");
  const ctx = withLoginIndicators(fakeCtx({pacerHome: seed, home: seed, now: NOW}));
  writeFileSync(join(seed, "strategy.yaml"), CLAUDE);
  const s = loadStrategy(ctx);
  const scope = accountEvidenceScope(s.accounts.claude!, s.hosts);
  const T1 = NOW + 3600, T2 = NOW + 7200;
  await recordExecutionEvidence(ctx, scope, {endedAt: NOW, exitCode: 1, timedOut: false, classification: "quota", until: T1});
  await recordExecutionEvidence(ctx, scope, {endedAt: NOW, exitCode: 1, timedOut: false, classification: "quota", until: T2});
  // Twin homes: the reference recomputes over the same state, the driver reads the same parts.
  const ts = fresh("native-limits-ts-"), rs = fresh("native-limits-rs-");
  cpSync(seed, ts, {recursive: true});
  cpSync(seed, rs, {recursive: true});
  const refCtx = withLoginIndicators(fakeCtx({pacerHome: ts, home: ts, now: NOW}));
  const st = await computeStatus({...refCtx, readOnly: true}, loadStrategy(refCtx), {profile: null});
  const parts = {accounts: st.accounts, providers: st.providers};
  const input = JSON.stringify({op: "limits.check", params: {}, home: rs, now: NOW, env: {PATH: "/usr/bin:/bin"}, brokerParts: JSON.parse(JSON.stringify(parts))}) + "\n";
  const actual = JSON.parse(execFileSync(driver(), [], {input}).toString());
  const expected = {result: await callOp(refCtx, "limits.check", {})};
  expect(actual).toEqual(expected);
  // The figure is the latest end (T2), not the binding window's first EXHAUSTED (T1).
  const row = (expected.result as {account: string; [k: string]: unknown}[]).find(a => a.account === "claude")!;
  expect(row).toMatchObject({verdict: "EXHAUSTED", usedPct: 100, window: "limit", resetsAt: T2});
}, 600_000);
