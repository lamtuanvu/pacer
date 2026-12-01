import { expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { executorLabel, modeWords, phaseWords, taskStatus, toneFor, verdictWords } from "../src/view-model/words";
import { ago, clock, elapsed } from "../src/view-model/format";
import { usageView } from "../src/view-model/usage";

test("service tones and verdicts map to one status tone table", () => {
  expect(["good", "info", "warn", "bad", "muted", "EXHAUSTED", "AHEAD", "NEAR_LIMIT", "EXPIRING", "ON_PACE", "BEHIND", "UNMETERED", "whatever"].map(toneFor))
    .toEqual(["good", "info", "warn", "bad", "neutral", "bad", "warn", "warn", "warn", "good", "good", "good", "neutral"]);
});

test("verdict words cover v1 provider verdicts and planner verdicts", () => {
  expect(verdictWords("AHEAD")).toBe("Ahead of pace");
  expect(verdictWords("EXHAUSTED")).toBe("Out of quota");
  expect(["behind", "on_pace", "ahead", "out", "unknown"].map(verdictWords)).toEqual(["Behind pace", "On pace", "Ahead of pace", "Out of quota", "Usage unknown"]);
  expect(verdictWords("nonsense")).toBe("Unknown");
});

test("phases and modes read as words", () => {
  expect(phaseWords("driving")).toBe("You're driving");
  expect(["starting", "working", "testing", "idle", "lost-contact", "queued", "other"].map(phaseWords))
    .toEqual(["Starting", "Editing", "Testing", "Idle", "Lost contact", "Queued", "other"]);
  expect(["strict", "normal", "relaxed", "emergency"].map(modeWords)).toEqual(["Strict", "Normal", "Relaxed", "Emergency"]);
});

test("moved task words keep their behaviour", () => {
  expect(taskStatus({ state: "running" })).toEqual({ label: "Working", tone: "info", glyph: "▶" });
  expect(taskStatus({ state: "done", review: { accepted: false } })).toEqual({ label: "Completed", tone: "good", glyph: "✓" });
  expect(executorLabel("codex#team@devbox", [{ name: "team" }])).toBe("Codex · team on devbox");
  expect(executorLabel(null)).toBe("Automatic");
});

test("relative and elapsed times", () => {
  expect(ago(100, 108)).toBe("8s ago");
  expect(ago(0, 840)).toBe("14m ago");
  expect(ago(0, 3 * 3600 + 5)).toBe("3h ago");
  expect(ago(0, 2 * 86400 + 5)).toBe("2d ago");
  expect(ago(10, 5)).toBe("0s ago");
  expect(elapsed(840)).toBe("14m");
  expect(elapsed(3900)).toBe("1h 05m");
});

test("absolute clock times are 24-hour and widen with age", () => {
  // TZ is Asia/Ho_Chi_Minh (UTC+7) in the test script. 2026-10-16 is a Friday.
  const now = Date.UTC(2026, 9, 16, 8, 0) / 1000; // 15:00 local
  expect(clock(Date.UTC(2026, 9, 16, 4, 58) / 1000, now)).toBe("11:58");
  expect(clock(Date.UTC(2026, 9, 13, 4, 58) / 1000, now)).toBe("Tue 11:58");
  expect(clock(Date.UTC(2026, 9, 1, 4, 58) / 1000, now)).toBe("1 Oct 11:58");
});

test("meter words live in usageView's summary", () => {
  // The record's composed captions: "63% of week used" and the states that are never marked "used".
  const now = Date.UTC(2026, 9, 16, 8, 0) / 1000;
  const record = usageView({ scope: { account: "a" }, source: "provider-cli", figure: { usedPct: 63, window: "weekly", lengthS: 7 * 86400, resetsAt: now + 86400 }, windows: [], limit: null, blockedRunners: [], observedAt: now, freshness: "fresh", verdict: "OK", eligibility: { state: "eligible", reasons: [], evaluatedAt: now, validUntil: null, evidenceAgeS: 0, availability: "ready", budget: "permitted", spendingRisk: "unknown" }, spend: null, error: null }, now);
  expect(record.summary).toBe("63% of week");
  expect(record.summaryUsed).toBe("63% of week used");
  expect(usageView(null, now).summary).toBe("Usage unknown");
});

test("view-model stays dependency-free", () => {
  const dir = join(import.meta.dir, "../src/view-model");
  for (const file of readdirSync(dir)) {
    const imports = [...readFileSync(join(dir, file), "utf8").matchAll(/from\s+"([^"]+)"/g)].map(m => m[1]!);
    for (const path of imports) {
      expect(path.startsWith("preact")).toBe(false);
      expect(path.startsWith("node:")).toBe(false);
      expect(path.includes("/app/")).toBe(false);
    }
  }
});

test("planner verdicts map to tones in the same table", () => {
  expect(["behind", "on_pace", "ahead", "out", "unknown"].map(toneFor)).toEqual(["good", "good", "warn", "bad", "neutral"]);
});

test("executor labels use proper names for known agents and accounts", () => {
  expect(executorLabel("local")).toBe("Local model");
  expect(executorLabel("byteplus")).toBe("BytePlus");
  expect(executorLabel("opencode#byteplus")).toBe("BytePlus");
  expect(executorLabel("gemini")).toBe("Gemini");
});

test("a failed step, blocked planner and adoption share Run blocked on every surface", async () => {
  const { attentionStatus, runBlocked } = await import("../src/view-model/words");
  for (const item of [
    { kind: "orchestrator_failed", id: "step_failed:run_1:build#1" },
    { kind: "orchestrator_failed", id: "orchestrator_failed:run_1" },
    { kind: "orchestrator_failed", id: "unresolved_wake:run_1" },
    { kind: "orchestrator_failed", gate: { kind: "adoption" } },
  ]) {
    expect(attentionStatus(item)).toEqual(runBlocked);
  }
});

test("every task, session, executor and pace state has a complete descriptor", async () => {
  const { sessionStatus, executorStatus, paceStatus, attentionStatus } = await import('../src/view-model/words');
  const groups = [
    ['needs_input', 'running', 'queued', 'done', 'partial', 'failed', 'limit', 'stopped'].map(state => taskStatus({state})),
    ['driving', 'starting', 'working', 'testing', 'idle', 'lost-contact', 'queued'].map(sessionStatus),
    ['ready', 'busy', 'full', 'failing', 'down', 'blocked', 'exhausted', 'disabled', 'checking'].map(executorStatus),
    ['behind', 'on_pace', 'ahead', 'out', 'unknown', 'UNMETERED', 'EXPIRING', 'EXPIRING_SOON'].map(paceStatus),
  ];
  for (const descriptor of groups.flat()) {
    expect(descriptor.label).not.toBe('Unknown');
    expect(['good', 'warn', 'bad', 'info', 'neutral']).toContain(descriptor.tone);
    expect(descriptor.glyph.length).toBeGreaterThan(0);
  }
  // OK has its own label ("Available") under the one verdict table (ADR 0030); it no longer aliases on_pace.
  for (const [old, current] of [['BEHIND','behind'], ['ON_PACE','on_pace'], ['AHEAD','ahead'], ['EXHAUSTED','out']]) {
    expect(paceStatus(old!)).toEqual(paceStatus(current!));
  }
  const task = {id:'finished', state:'done', progress:{phase:'testing'}};
  expect(attentionStatus({kind:'review',taskId:task.id}, [task]).label).toBe('Review requested');
  expect(taskStatus(task)).toEqual({label:'Completed',tone:'good',glyph:'✓'});
  expect(paceStatus('unknown').glyph).not.toBe(taskStatus(task).glyph);
  expect(taskStatus({...task,review:{accepted:true}})).toEqual({label:'Completed',tone:'good',glyph:'✓'});
  expect(taskStatus({...task,dismissed:true}).label).toBe('Completed');
  expect(taskStatus({state:'running',progress:{phase:'idle'}})).toEqual(sessionStatus('idle'));
  for (const getter of [sessionStatus, executorStatus, paceStatus]) expect(getter('future_state').tone).toBe('neutral');
});

test("executor warnings distinguish task history from a failed readiness check", async () => {
  const { executorRowStatus } = await import("../src/view-model/words");
  expect(executorRowStatus({ state: "failing", recentFailures: 6, lastCheck: { passed: true } }))
    .toEqual({ label: "Recent task failures", tone: "warn", glyph: "!" });
  expect(executorRowStatus({ state: "failing", recentFailures: 6, lastCheck: { passed: false } }).label)
    .toBe("Failing");
  expect(executorRowStatus({ state: "failing", recentFailures: 2 }).label).toBe("Recent task failures");
  expect(executorRowStatus({ state: "ready", recentFailures: 1, lastCheck: { passed: true } }).label).toBe("Ready");
});

test("execution status is independent of verdict and unrecorded outcomes are neutral", async () => {
 const {taskOutcome}=await import("../src/view-model/words");
 expect(taskStatus({state:"done"}).label).toBe("Completed");
 expect(taskStatus({state:"partial",review:{accepted:true}}).label).toBe("Incomplete");
 expect(taskStatus({state:"failed",review:{accepted:true}}).label).toBe("Failed");
 expect(taskOutcome({state:"done"})).toMatchObject({label:"Outcome not recorded",tone:"neutral"});
 expect(taskOutcome({state:"done",review:{accepted:true}}).label).toBe("Accepted");
});
