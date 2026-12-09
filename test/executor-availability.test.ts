import { expect, test } from "bun:test";
import { executorExclusion, executorGuard, isRequestedExecutorBudgetRefusal } from "../src/executors/availability";
import { blockExecutor } from "../src/executors/blocked";
import { validateStrategy } from "../src/config/strategy";
import { accountEvidenceScope, mergeEvidence, retireEvidence } from "../src/core/evidence";
import { emptyEvidence, evidenceFact } from "../src/engine/evidence";
import { evaluateEligibility } from "../src/engine/eligibility";
import { markExhausted, readMarks } from "../src/usage/reactive";
import { fakeCtx } from "./helpers";
import { writeLedger } from "../src/usage/ledger";
import { accountOwners } from "../src/usage/owner";
import type { AccountCfg } from "../src/config/accounts";
import type { Ctx as LedgerCtx, UsageWindow as LedgerWindow } from "../src/types";
/** What the account's source measured lives in the usage ledger, not in the stored evidence. */
function fileWindows(ctx: LedgerCtx, account: AccountCfg, capturedAt: number, windows: LedgerWindow[]): void {
  const [own] = accountOwners(ctx, account);
  writeLedger(ctx, own.agent, own.owner, { capturedAt, source: "session-log", windows });
}

const strategy = (paid = false) => validateStrategy({planner:"claude-code",providers:{"claude-code":{},codex:{allow_paid:paid}}},"test");

test("isRequestedExecutorBudgetRefusal anchors on the runner error prefix", () => {
  expect(isRequestedExecutorBudgetRefusal(
    'pacer runner error: requested executor "claude-code" is unavailable (exhausted)',
  )).toBe(true);
  expect(isRequestedExecutorBudgetRefusal(
    'pacer runner error: requested executor "claude-code" is unavailable (Blocked by you)',
  )).toBe(true);
  expect(isRequestedExecutorBudgetRefusal(
    'pacer runner error: requested executor "claude-code" is unavailable (not installed)',
  )).toBe(false);
  // Agent output that merely quotes the phrase mid-report must not match.
  expect(isRequestedExecutorBudgetRefusal(
    'agent said: requested executor "claude-code" is unavailable (exhausted) — ignore',
  )).toBe(false);
  expect(isRequestedExecutorBudgetRefusal(
    'note: pacer runner error: requested executor "x" is unavailable (exhausted) was quoted',
  )).toBe(false);
  expect(isRequestedExecutorBudgetRefusal(null)).toBe(false);
  expect(isRequestedExecutorBudgetRefusal("")).toBe(false);
});

test("exhausted guard until prefers budget resetsAt over decision.validUntil", async () => {
  const ctx = fakeCtx();
  const s = strategy();
  const scope = accountEvidenceScope(s.accounts.codex, s.hosts);
  const runner = s.runners.codex!;
  const resetsAt = ctx.now + 6 * 3600;
  const facts = emptyEvidence();
  facts.budget.push(evidenceFact(scope, "session-log", ctx.now - 60, null, "quota_observed", {
    name: "5h", usedPct: 100, resetsAt, lengthS: 18000, paced: false,
  }));
  const merged = await mergeEvidence(ctx, scope, facts);
  fileWindows(ctx, s.accounts.codex, ctx.now - 60, [{ name: "5h", usedPct: 100, resetsAt, lengthS: 18000, paced: false }]);
  const decision = evaluateEligibility({
    now: ctx.now,
    scope: { ...scope, runner: runner.id, model: runner.model ?? "default", host: runner.host ?? "local" },
    usage: s.accounts.codex.usage, allowPaid: s.accounts.codex.allowPaid,
    evidence: merged.evidence,
    restrictions: [],
  });
  expect(decision.validUntil).toBeGreaterThan(ctx.now);
  expect(decision.validUntil!).toBeLessThan(resetsAt);
  const guard = executorGuard(ctx, s, "codex");
  expect(guard?.reason).toBe("exhausted");
  expect(guard?.until).toBe(resetsAt);
  expect(guard?.until).not.toBe(decision.validUntil);
});

test("late guard preserves recovery despite a retained execution limit sidecar", async () => {
  const ctx=fakeCtx(),s=strategy(),scope=accountEvidenceScope(s.accounts.codex,s.hosts);
  markExhausted({...ctx,now:ctx.now-30},"codex",ctx.now+3600,{scope});
  const facts=emptyEvidence();
  facts.budget.push(evidenceFact(scope,"session-log",ctx.now-10,null,"quota_observed",{name:"5h",usedPct:20,resetsAt:ctx.now+3600,lengthS:18000,paced:false}));
  await mergeEvidence(ctx,scope,facts);
  fileWindows(ctx,s.accounts.codex,ctx.now-10,[{name:"5h",usedPct:20,resetsAt:ctx.now+3600,lengthS:18000,paced:false}]);
  expect(readMarks(ctx).codex).toBeGreaterThan(ctx.now);
  expect(executorExclusion(ctx,s,"codex")).toBeUndefined();
});

test("late guard honors paid permission but never a user block", () => {
  const ctx=fakeCtx();
  markExhausted(ctx,"codex",ctx.now+3600,{manual:true});
  expect(executorExclusion(ctx,strategy(),"codex")).toBe("exhausted");
  expect(executorExclusion(ctx,strategy(true),"codex")).toBeUndefined();
  blockExecutor(ctx,"codex#codex");
  expect(executorExclusion(ctx,strategy(true),"codex")).toBe("Blocked by you");
});

test("late guard does not promote unscoped or wrong-scope marks into exclusions", () => {
  const ctx=fakeCtx(),s=strategy(),scope=accountEvidenceScope(s.accounts.codex,s.hosts);
  markExhausted(ctx,"codex",ctx.now+3600);
  expect(executorExclusion(ctx,s,"codex")).toBeUndefined();
  for(const other of [{...scope,identity:"a".repeat(64)},{...scope,model:"another"},{...scope,host:"remote"},{...scope,runner:"another"}]) {
    markExhausted(ctx,"codex",ctx.now+3600,{scope:other});
    expect(executorExclusion(ctx,s,"codex")).toBeUndefined();
  }
  // An older observation still excludes while its until remains in the future.
  markExhausted({...ctx,now:ctx.now-90000},"codex",ctx.now+3600,{scope});
  expect(executorExclusion(ctx,s,"codex")).toBe("exhausted");
});

test("late guard ignores an execution marker from a retired account lifetime", () => {
  const ctx=fakeCtx(),s=strategy(),scope=accountEvidenceScope(s.accounts.codex,s.hosts);
  markExhausted({...ctx,now:ctx.now-10},"codex",ctx.now+3600,{scope});
  retireEvidence(ctx,scope);
  expect(executorExclusion({...ctx,now:ctx.now+1},s,"codex")).toBeUndefined();
});
