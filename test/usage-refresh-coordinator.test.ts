import { afterEach, expect, test } from "bun:test";
import { chmodSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { refreshAccountUsage } from "../src/usage/refresh";
import { readAccountUsage } from "../src/usage";
import { loadStrategy } from "../src/config/strategy";
import { fakeCtx as pluginFixtureCtx, cleanupUsageFixtures } from "./usage-plugin-fixtures";

afterEach(cleanupUsageFixtures);

function setup() {
  const ctx = pluginFixtureCtx({ now: 1_800_000_000, run: async () => { throw Error("host run bypass"); } });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\naccounts:\n  claude-code: {kind: claude}\n  codex: {kind: codex}\nrouting: [{default: [codex]}]\n");
  return ctx;
}

function syntheticCodex(ctx: ReturnType<typeof setup>, pct: number) {
  const executable = join(ctx.home, "codex-refresh-fixture");
  const invocations = join(ctx.home, "codex-refresh-invocations");
  const failure = join(ctx.home, "codex-refresh-fail");
  const response = JSON.stringify({ id: 2, result: { rateLimits: {
    primary: { usedPercent: pct, windowDurationMins: 300, resetsAt: 1_800_003_600 },
  } } }) + "\n";
  writeFileSync(executable, `#!${process.execPath}\nconst fs=require("node:fs");\nfs.appendFileSync(${JSON.stringify(invocations)},"call\\n");\nlet input="",answered=false;\nprocess.stdin.on("data",part=>{input+=part;if(answered||!input.includes("account/rateLimits/read"))return;answered=true;if(fs.existsSync(${JSON.stringify(failure)})){process.stderr.write("offline");process.exit(1)}process.stdout.write(${JSON.stringify(response)})});\nprocess.stdin.on("end",()=>process.exit(0));\n`);
  chmodSync(executable, 0o700);
  const previous = ctx.which;
  ctx.which = name => name === "codex" ? executable : previous(name);
  return { invocations, failure };
}

test("simultaneous idle refreshes of one account share one provider request", async () => {
  const ctx = setup();
  const { invocations } = syntheticCodex(ctx, 23);
  const first = refreshAccountUsage(ctx, "codex");
  const second = refreshAccountUsage(ctx, "codex");
  const results = await Promise.all([first, second]);
  expect(readFileSync(invocations, "utf8").trim().split("\n")).toHaveLength(1);
  expect(results[0]).toEqual(results[1]);
  expect(results[0]).toMatchObject({ outcome: "updated", capturedAt: ctx.now, source: "provider-cli" });
});

test("a refresh seconds after another, with the same figures, still reports a new observation", async () => {
  const ctx = setup();
  syntheticCodex(ctx, 23);
  expect(await refreshAccountUsage(ctx, "codex")).toMatchObject({ outcome: "updated", capturedAt: ctx.now });
  // Inside the 30 s window in which passive reports with identical figures are not rewritten.
  const soon = { ...ctx, now: ctx.now + 5 };
  expect(await refreshAccountUsage(soon, "codex")).toMatchObject({ outcome: "updated", capturedAt: soon.now });
});

test("a failed active refresh leaves the previous measured reading and its age untouched", async () => {
  const ctx = setup();
  const { failure } = syntheticCodex(ctx, 46);
  await refreshAccountUsage(ctx, "codex");
  writeFileSync(failure, "offline");
  ctx.now += 300;
  const result = await refreshAccountUsage(ctx, "codex");
  const strategy = loadStrategy(ctx);
  const reading = await readAccountUsage(ctx, strategy.accounts.codex, [strategy.runners.codex], false, true);
  expect(result).toMatchObject({ outcome: "failed", capturedAt: 1_800_000_000 });
  expect(reading.windows[0]?.usedPct).toBe(46);
  expect(reading.capturedAt).toBe(1_800_000_000);
  expect(reading.stale).toBe(false);
});

test("an Ark CLI sign-in failure reports the availability beside the last good reading", async () => {
  let expired = false;
  const ctx = pluginFixtureCtx({ now: 1_800_000_000, run: async () => ({ code: 0, stderr: "", stdout: JSON.stringify({ items: [{
    product: "coding-plan", subscribed: !expired,
    ...(expired ? { error: "requires BytePlus Ark SSO STS, please run `arkcli auth login`" } : { periods: [{label:"weekly",percent:18}] }),
  }] }) }) });
  const account = { name: "coding-plan", kind: "endpoint", source: "opencode", usage: "quota", quotaSource: "arkcli" } as const;
  await readAccountUsage(ctx, account as never, []);
  expired = true;
  ctx.now += 300;
  const reading = await readAccountUsage(ctx, account as never, [], true);
  // The sign-in failure was observed now; the usage reading keeps the time it was captured.
  expect(reading.alternatives?.[0]).toMatchObject({capturedAt: 1_800_000_300, windows: [], availability: {state:"unknown",reason:"authentication_failed"}});
  expect(reading.availability).toBeUndefined();
  expect(reading.windows.map(w => w.usedPct)).toEqual([18]);
  expect(reading.capturedAt).toBe(1_800_000_000);
});

test("a malformed Ark CLI refresh keeps the measured windows and reports the failure beside them", async () => {
  let malformed = false;
  const ctx = pluginFixtureCtx({ now: 1_800_000_000, run: async () => ({ code: 0, stderr: "", stdout: JSON.stringify(malformed ? {} : { items: [{
    product: "coding-plan", subscribed: true, periods: [{ label: "weekly", percent: 18 }],
  }] }) }) });
  const account = { name: "coding-plan", kind: "endpoint", source: "opencode", usage: "quota", quotaSource: "arkcli" } as const;
  await readAccountUsage(ctx, account as never, []);
  malformed = true;
  ctx.now += 300;
  const reading = await readAccountUsage(ctx, account as never, [], true);
  expect(reading.windows[0]?.usedPct).toBe(18);
  expect(reading.capturedAt).toBe(1_800_000_000);
  expect(reading.stale).toBe(false);
  expect(reading.alternatives?.[0]).toMatchObject({ capturedAt: 1_800_000_300, availability: { state: "unknown", reason: "subscription_response_invalid" } });
  expect(reading.error).toBe("invalid coding-plan subscription response");
});

test("an undated Codex reading stays, with the failure beside it, when a later refresh fails", async () => {
  const ctx = setup(), strategy = loadStrategy(ctx), account = strategy.accounts.codex;
  const sessions = join(ctx.home, ".codex", "sessions");
  mkdirSync(sessions, { recursive: true });
  // A log line with no timestamp: it has windows but cannot be filed in the ledger.
  writeFileSync(join(sessions, "rollout-undated.jsonl"), JSON.stringify({ payload: { rate_limits: { primary: { used_percent: 28, window_minutes: 300, resets_in_seconds: 3600 } } } }) + "\n");
  const first = await readAccountUsage(ctx, account, [strategy.runners.codex]);
  expect(first).toMatchObject({ capturedAt: null, windows: [{ name: "5h", usedPct: 28 }] });
  expect(first.error).toBeUndefined();
  const { failure } = syntheticCodex(ctx, 50);
  writeFileSync(failure, "");
  const after = await readAccountUsage({ ...ctx, now: ctx.now + 5 }, account, [strategy.runners.codex], true);
  expect(after.error).toBeDefined();
  expect(after).toMatchObject({ capturedAt: null, windows: [{ name: "5h", usedPct: 28 }] });
});

test("what a failing source says about the account keeps its own time beside an undated reading", async () => {
  const { undatedReading } = await import("../src/usage");
  const { accountEvidenceScope } = await import("../src/core/evidence");
  const { emptyEvidence, readingEvidence, reconcileEvidence } = await import("../src/engine/evidence");
  const { evaluateEligibility } = await import("../src/engine/eligibility");
  const now = 1_800_000_000;
  const windows = [{ name: "5h", usedPct: 28, resetsAt: null, lengthS: 18000, paced: false }];
  const collected = { windows, capturedAt: null, stale: true, source: "provider-cli" as const, error: "usage command failed", collectedAt: now - 3,
    availability: { state: "unavailable" as const, reason: "credits_exhausted", validUntil: null } };
  const shown = undatedReading(collected, now);
  expect(shown).toMatchObject({ windows, capturedAt: null, error: "usage command failed" });
  expect(shown.availability).toBeUndefined();
  expect("collectedAt" in shown).toBe(false);
  expect(shown.alternatives).toEqual([{ windows: [], capturedAt: now - 3, stale: false, source: "provider-cli", availability: collected.availability }]);
  // With a time, the fact excludes the account; without one it would be ignored.
  const account = loadStrategy(setup()).accounts.codex, scope = accountEvidenceScope(account);
  const state = (reading: Parameters<typeof readingEvidence>[1]) => evaluateEligibility({ now, scope, usage: "quota", allowPaid: false, evidence: reconcileEvidence(emptyEvidence(), readingEvidence(scope, reading, "quota"), now), restrictions: [] }).state;
  expect(state(shown)).toBe("ineligible");
  expect(state(collected)).not.toBe("ineligible");
  // Without a failure nothing moves: the reading is returned as the source gave it.
  const { error: _error, ...quiet } = collected;
  expect(undatedReading(quiet, now)).toEqual({ windows, capturedAt: null, stale: true, source: "provider-cli", availability: collected.availability });
});

test("passive Claude refresh reports unchanged rather than making old data fresh", async () => {
  const ctx = setup();
  const result = await refreshAccountUsage(ctx, "claude-code");
  expect(result).toMatchObject({ capability: "passive-log", outcome: "unchanged", capturedAt: null });
});


test("independent Codex polling recovers persisted 0h and exhausted quota without dispatch", async () => {
  const { accountEvidenceScope, mergeEvidence, readEvidence } = await import("../src/core/evidence");
  const { emptyEvidence, evidenceFact, readingEvidence } = await import("../src/engine/evidence");
  const { evaluateEligibility } = await import("../src/engine/eligibility");
  const ctx = setup(), strategy = loadStrategy(ctx), account = strategy.accounts.codex;
  const scope = accountEvidenceScope(account);
  await mergeEvidence(ctx, scope, { ...emptyEvidence(), budget: [evidenceFact(scope, "session-log", ctx.now - 86400, null, "quota_observed",
    { name: "0h", usedPct: null, resetsAt: null, lengthS: 0, paced: false })] });
  const poll = async () => {
    await refreshAccountUsage(ctx, "codex");
    const reading = await readAccountUsage(ctx, account, [strategy.runners.codex], false, true, strategy.hosts);
    return mergeEvidence(ctx, scope, readingEvidence(scope, reading, "quota"));
  };
  const { invocations } = syntheticCodex(ctx, 100);
  const exhausted = await poll();
  expect(evaluateEligibility({ now: ctx.now, scope, usage: "quota", allowPaid: false, evidence: exhausted.evidence, restrictions: [] }).state).toBe("ineligible");
  expect(readEvidence(ctx, scope).evidence.facts.budget.some(f => f.value.name === "0h")).toBe(false);
  ctx.now += 60;
  syntheticCodex(ctx, 15);
  const recovered = await poll();
  expect(evaluateEligibility({ now: ctx.now, scope, usage: "quota", allowPaid: false, evidence: recovered.evidence, restrictions: [] }).state).toBe("eligible");
  expect(readFileSync(invocations, "utf8").trim().split("\n")).toHaveLength(2);
});


test("an account first seen without a subscription is excluded at once, with nothing filed", async () => {
  const { computeStatus } = await import("../src/engine/status");
  const { validateStrategy } = await import("../src/config/strategy");
  const { existsSync } = await import("node:fs");
  const ctx = pluginFixtureCtx({ now: 1_800_000_000, run: async () => ({ code: 0, stderr: "", stdout: JSON.stringify({ items: [{ product: "coding-plan", subscribed: false }] }) }) });
  const s = validateStrategy({ planner: "claude-code", accounts: { "claude-code": { kind: "claude" },
    plan: { kind: "endpoint", model: "coding-plan/x", usage: "quota", quota_source: "arkcli" } }, routing: [{ default: ["opencode#plan"] }] }, "test");
  const reading = await readAccountUsage(ctx, s.accounts.plan!, []);
  expect(reading.capturedAt).toBeNull();
  expect(reading.alternatives?.[0]).toMatchObject({ capturedAt: 1_800_000_000, availability: { state: "unavailable", reason: "subscription_missing" } });
  const st = await computeStatus(ctx, s, { profile: null });
  const provider = st.providers.find(p => p.account === "plan")!;
  expect(provider.eligibility?.state).toBe("ineligible");
  expect(provider.eligibility?.reasons.map(r => r.code)).toContain("subscription_missing");
  expect(existsSync(`${ctx.pacerHome}/usage`)).toBe(false);
});

test("a source that keeps failing is one observation per collection, not one per status computation", async () => {
  const { computeStatus } = await import("../src/engine/status");
  const { validateStrategy } = await import("../src/config/strategy");
  const { accountEvidenceScope, readEvidence } = await import("../src/core/evidence");
  const ctx = pluginFixtureCtx({ now: 1_800_000_000, run: async () => ({ code: 0, stderr: "", stdout: JSON.stringify({ items: [{ product: "coding-plan", subscribed: false }] }) }) });
  const s = validateStrategy({ planner: "claude-code", accounts: { "claude-code": { kind: "claude" },
    plan: { kind: "endpoint", model: "coding-plan/x", usage: "quota", quota_source: "arkcli" } }, routing: [{ default: ["opencode#plan"] }] }, "test");
  const revision = () => readEvidence(ctx, accountEvidenceScope(s.accounts.plan!, s.hosts)).revision;
  await computeStatus(ctx, s, { profile: null });
  const first = revision();
  for (let i = 0; i < 4; i++) { ctx.now += 5; await computeStatus(ctx, s, { profile: null }); }
  // Read back four times inside the minute: the same failure, the same evidence.
  expect(revision()).toBe(first);
  const reading = await readAccountUsage(ctx, s.accounts.plan!, []);
  expect(reading.alternatives?.[0]?.capturedAt).toBe(1_800_000_000);
  expect(reading).not.toHaveProperty("collectedAt");
});
