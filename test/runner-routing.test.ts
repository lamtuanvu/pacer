import { eligibility } from "./fixtures/eligibility";
import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { validateStrategy, loadStrategy } from "../src/config/strategy";
import type { RunnerEvidenceTool } from "../src/config/accounts";
import { defaultHooks } from "../src/classify/hooks";
import type { Status } from "../src/engine/status";
import { ruleFor } from "../src/engine/rank";
import { runTask, type RunnerDeps } from "../src/tasks/runner";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import type { TaskState } from "../src/tasks/types";
import { registerWork } from "../src/dispatch/work";
import { dispatchDatabase } from "../src/dispatch/store";
import { drainQueue } from "../src/tasks/drain";
import { queueDeps, queueTask } from "./queue-helpers";
import { pause } from "../src/core/pause";
import { writeProjectStrategy } from "../src/config/project-strategies";
import { projectReferences } from "../src/engine/project-routing";
import { resolveRepo } from "../src/core/repos";
import { fakeCtx, gitRepo, realRun } from "./helpers";
import { pairStrategy } from "./fixtures/balance-pair";

const strategy = validateStrategy({
  planner: "claude-code", providers: { "claude-code": {}, codex: {}, cursor: {} },
  pacing: { policy: "priority" },
  routing: [{ kinds: ["tests", "refactor"], executors: ["codex", "cursor"] }, { default: ["cursor"] }],
}, "/x");
function setup(kind: string | null = "tests") {
  const ctx = fakeCtx();
  const task = createTask(ctx, { brief: { goal: "g", repo: ctx.home, acceptance: "true" }, kind, requestedExecutor: null, timeoutS: 60 });
  let reads = 0;
  const deps: RunnerDeps = {
    loadStrategy: () => strategy,
    computeStatus: async () => ({
      generatedAt: ctx.now, strategy: "default", planner: "claude-code", mode: "normal", disabled: false, calendarPace: true,
      accounts: [{ name: strategy.runners.cursor.account, kind: "cursor", verdict: "ON_PACE", pacePct: null, resetsAt: null, stale: false, source: null, capturedAt: null, runners: ["cursor"], usedPct: ++reads === 1 ? 3 : 4.2, window: "week", spendUsd: null }],
      providers: Object.keys(strategy.providers).map(id => ({ id, eligibility: eligibility(), usage: "quota", windows: [], binding: null, verdict: "ON_PACE", installed: true, stale: false, ...(id === "codex" ? { blockedReason: "manual" } : {}) })),
      executors: { ranked: [], excluded: [] },
    } as Status),
    hooks: { ...defaultHooks, taskKind: async () => "tests" },
    runAttempt: async () => ({ exec: { code: 0, stdout: "", stderr: "", timedOut: false }, report: "report", attempt: { executor: "cursor", model: null, startedAt: 1, endedAt: 2, exitCode: 0, timedOut: false, limitHit: false, log: "" } }),
    verifyRepo: async () => ({ files: "(no changes)" }),
  };
  return { ctx, task, deps };
}

test("records the matching rule, choice, exclusions and account readings", async () => {
  const { ctx, task, deps } = setup();
  const result = await runTask(ctx, task.id, deps);
  expect(result.state).toBe("done");
  expect(result.attempts[0].routing).toMatchObject({ kind: "tests", kindSource: "brief", rule: "tests, refactor", chosen: "cursor", why: "on pace", skipped: [{ executor: "codex", reason: "Blocked by you" }] });
  expect(result.attempts[0].usageAtStart).toMatchObject({ account: strategy.runners.cursor.account, usedPct: 3, window: "week", at: expect.any(Number) });
  expect(result.attempts[0].usageAtEnd).toMatchObject({ account: strategy.runners.cursor.account, usedPct: 4.2, window: "week" });
});
test("records classifier as the source when no kind was supplied", async () => {
  const { ctx, task, deps } = setup(null);
  expect((await runTask(ctx, task.id, deps)).attempts[0].routing?.kindSource).toBe("classifier");
});
test("ruleFor preserves routing fallback and index", () => {
  expect(ruleFor("tests", strategy)).toEqual({ index: 0, kinds: ["tests", "refactor"] });
  expect(ruleFor(null, strategy)).toEqual({ index: 1, kinds: null });
});
test("the testing phase is persisted before verification", async () => {
  const { ctx, task, deps } = setup();
  let phase: string | undefined;
  deps.verifyRepo = async () => { phase = readTask(ctx, task.id)?.progress?.phase; return { files: "" }; };
  await runTask(ctx, task.id, deps);
  expect(phase).toBe("testing");
});
test("persists the routing decision and starting usage before launching", async () => {
  const { ctx, task, deps } = setup();
  const run = deps.runAttempt!;
  let checkpoint: unknown;
  deps.runAttempt = async (...args) => { checkpoint = readTask(ctx, task.id)?.pendingAttempt; return run(...args); };
  const result = await runTask(ctx, task.id, deps);
  expect(checkpoint).toMatchObject({ routing: { chosen: "cursor" }, usageAtStart: { usedPct: 3 } });
  expect(result.pendingAttempt).toBeUndefined();
});
test("an unavailable end reading does not lose the attempt", async () => {
  const { ctx, task, deps } = setup();
  const status = deps.computeStatus;
  let calls = 0;
  deps.computeStatus = async (...args) => { if (++calls === 3) throw Error("usage unavailable"); return status(...args); };
  const result = await runTask(ctx, task.id, deps);
  expect(result.state).toBe("done");
  expect(result.attempts[0].usageAtEnd).toMatchObject({ account: strategy.runners.cursor.account, usedPct: null, window: null });
});

test("a newly ineligible preflight never dispatches the selected executor", async () => {
  const { ctx, task, deps } = setup();
  const status = deps.computeStatus;
  let calls = 0, launched = false;
  deps.computeStatus = async (...args) => {
    const st = await status(...args);
    if (++calls > 1) for (const provider of st.providers) provider.eligibility = {
      state: "ineligible", reasons: [{ code: "subscription_missing", evidenceIds: [] }], evaluatedAt: ctx.now,
      validUntil: ctx.now + 600, evidenceAgeS: 0, availability: "unavailable", budget: "unknown", spendingRisk: "unknown",
    };
    return st;
  };
  deps.runAttempt = async () => { launched = true; throw Error("must not launch"); };
  await runTask(ctx, task.id, deps);
  expect(launched).toBe(false);
});

test("a configuration change during refresh is rechecked before dispatch", async () => {
  const { ctx, task, deps } = setup();
  const status = deps.computeStatus;
  let current = strategy, calls = 0, launched = false;
  deps.loadStrategy = () => current;
  deps.computeStatus = async (...args) => {
    const st = await status(...args);
    if (++calls === 2) current = { ...strategy, runners: { ...strategy.runners, cursor: { ...strategy.runners.cursor, enabled: false } } };
    return st;
  };
  deps.runAttempt = async () => { launched = true; throw Error("must not launch"); };
  await runTask(ctx, task.id, deps);
  expect(launched).toBe(false);
});
test("routing for strict work checks installed binaries on the service PATH; other work uses the login PATH", async () => {
  for (const strict of [true, false]) {
    const { ctx, task, deps } = setup();
    if (strict) registerWork(ctx, task.id);
    // PACER_ENFORCEMENT_MODE is only set for the attempt, not while routing.
    expect(ctx.env.PACER_ENFORCEMENT_MODE).toBeUndefined();
    const compute = deps.computeStatus, seen: (boolean | undefined)[] = [];
    deps.computeStatus = (c, s, opts) => { seen.push(opts?.servicePath); return compute(c, s, opts); };
    await runTask(ctx, task.id, deps).catch(() => undefined);
    expect(seen[0]).toBe(strict);
  }
});

function pairSetup(balance: "off" | "least-loaded") {
  const s = pairStrategy(balance);
  const ctx = fakeCtx();
  const mk = (goal: string, requestedExecutor: string | null = null) =>
    createTask(ctx, { brief: { goal, repo: ctx.home }, kind: null, requestedExecutor, timeoutS: 60 });
  const deps: RunnerDeps = {
    loadStrategy: () => s,
    computeStatus: async () => ({
      generatedAt: ctx.now, strategy: "test", planner: "claude-code", mode: "normal", disabled: false, calendarPace: true,
      accounts: [],
      providers: Object.keys(s.providers).map(id => ({ id, eligibility: eligibility(), usage: "quota", windows: [], binding: null, verdict: "ON_PACE", installed: true, stale: false })),
      executors: { ranked: [], excluded: [] },
    } as Status),
    hooks: { ...defaultHooks, taskKind: async () => null },
    runAttempt: async (_ctx, cfg) => ({ exec: { code: 0, stdout: "", stderr: "", timedOut: false }, report: "report", attempt: { executor: cfg.id, model: null, startedAt: 1, endedAt: 2, exitCode: 0, timedOut: false, limitHit: false, log: "" } }),
    verifyRepo: async () => ({ files: "" }),
  };
  return { ctx, mk, deps };
}

test("balance on: back-to-back admissions under the slots lock pick different executors", async () => {
  const { ctx, mk, deps } = pairSetup("least-loaded");
  const a = mk("first"), b = mk("second");
  // Hold the first attempt until the second admission has finished reserving,
  // so the second admission counts the first (state running, executor set).
  let release!: () => void;
  const gate = new Promise<void>(r => {release = r;});
  const run = deps.runAttempt!;
  let held = false;
  deps.runAttempt = async (...args) => {
    if (!held) { held = true; await gate; }
    return run(...args);
  };
  const pa = runTask(ctx, a.id, deps);
  // Wait until the first admission reserved its executor (set inside the slots lock).
  for (let i = 0; i < 500 && readTask(ctx, a.id)?.state !== "running"; i++) await new Promise(r => setTimeout(r, 5));
  expect(readTask(ctx, a.id)?.executor).toBe("codex");
  const pb = runTask(ctx, b.id, deps);
  // The second admission must count the first; release the first attempt only after it settled.
  for (let i = 0; i < 500 && readTask(ctx, b.id)?.state !== "done"; i++) await new Promise(r => setTimeout(r, 5));
  release();
  await Promise.all([pa, pb]);
  expect([readTask(ctx, a.id)?.attempts[0].executor, readTask(ctx, b.id)?.attempts[0].executor].sort()).toEqual(["codex", "opencode#tse"]);
});

test("balance off: back-to-back admissions both take the first-ranked executor", async () => {
  const { ctx, mk, deps } = pairSetup("off");
  const a = mk("first"), b = mk("second");
  const results = await Promise.all([runTask(ctx, a.id, deps), runTask(ctx, b.id, deps)]);
  expect(results[0].attempts[0].executor).toBe("codex");
  expect(results[1].attempts[0].executor).toBe("codex");
});

test("balance on: a requested executor still runs there even when it is more loaded", async () => {
  const { ctx, mk, deps } = pairSetup("least-loaded");
  // codex already holds a slot; the balanced order would put tse first.
  const busy = mk("busy");
  updateTask(ctx, busy.id, t => { t.state = "running"; t.executor = "codex"; });
  const task = mk("requested", "codex");
  const result = await runTask(ctx, task.id, deps);
  expect(result.attempts[0].executor).toBe("codex");
});

test("balance on: routing.why starts with least loaded when balance changed the pick", async () => {
  const { ctx, mk, deps } = pairSetup("least-loaded");
  const busy = mk("busy");
  updateTask(ctx, busy.id, t => { t.state = "running"; t.executor = "codex"; });
  const task = mk("balanced");
  const result = await runTask(ctx, task.id, deps);
  expect(result.attempts[0].routing?.why.startsWith("least loaded")).toBe(true);
  expect(result.attempts[0].routing?.chosen).toBe("opencode#tse");
});

test("balance on: a managed dispatch engine's first choice runs even when the drain reserved another executor", async () => {
  // Dispatch engines own their ranking. The drain balances a queued managed task onto the
  // emptier tse while the engine's own first choice is codex; the engine's choice must run,
  // not the drain reservation. The ladder step ties on every factor, so it falls back to the
  // candidate order: alphabetical, where codex sorts ahead of opencode#tse.
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), JSON.stringify({
    planner: "claude-code",
    accounts: {"claude-code": {kind: "claude"}, codex: {kind: "codex"}, tse: {kind: "endpoint", usage: "quota", quota_source: "arkcli"}},
    // Medium keeps codex in the task's target tier bucket.
    runners: {codex: {max_tasks: 3, models: [{id: "provider/deep", tier: "medium"}]}, "opencode#tse": {model: "go/t", max_tasks: 3}},
    pacing: {policy: "priority", order: ["codex", "opencode#tse"], balance: "least-loaded"},
    routing: [{default: ["codex", "opencode#tse"]}],
    dispatch: {steps: [{id: "fixture", capacity: "unknown"}]},
  }));
  const s = loadStrategy(ctx);
  const deps = queueDeps(s);
  const busy = queueTask(ctx, "busy");
  updateTask(ctx, busy.id, t => {t.state = "running"; t.executor = "codex";});
  const task = queueTask(ctx, "managed");
  registerWork(ctx, task.id, {});
  // New managed work requires strict enforcement; it stays cooperative like existing work (#392).
  dispatchDatabase(ctx).run("UPDATE work_nodes SET options=json_set(options,'$.delegationEnforcement','cooperative') WHERE task_id=?", [task.id]);
  updateTask(ctx, task.id, t => {t.queue = {reason: "no_slot", since: ctx.now, position: 1};});
  expect(await drainQueue(ctx, () => process.pid, deps)).toEqual([task.id]);
  expect(readTask(ctx, task.id)).toMatchObject({state: "running", executor: "opencode#tse"});
  const result = await runTask(ctx, task.id, deps);
  expect(result.attempts[0].executor).toBe("codex");
}, 10_000);

test("balance on: a retry after the first executor failed is not described as least loaded when load did not change the pick", async () => {
  // codex fails its refreshed launch evidence, so the runner retries. The retry admission
  // ranks codex again (it is eligible there), and the only untried candidate tse is the pick
  // before and after balancing; the note must not claim "least loaded (… codex ahead in order)".
  const { ctx, mk, deps } = pairSetup("least-loaded");
  const task = mk("retry");
  const compute = deps.computeStatus!;
  let calls = 0;
  deps.computeStatus = async (...args) => {
    const st = await compute(...args);
    const failing = ++calls === 2;
    return {...st, providers: st.providers.map(p => p.id === "codex" ? {...p, eligibility: failing ? eligibility("ineligible") : eligibility()} : p)};
  };
  const result = await runTask(ctx, task.id, deps);
  expect(result.attempts[0].executor).toBe("opencode#tse");
  expect(result.attempts[0].routing?.why).toBeTruthy();
  expect(result.attempts[0].routing?.why.startsWith("least loaded")).toBe(false);
  expect(result.attempts[0].routing?.chosen).toBe("opencode#tse");
});

function withTools(lists: Record<string, Array<"browser" | "desktop" | "tui">>) {
  const parsed = validateStrategy({
    planner: "claude-code", providers: { "claude-code": {}, codex: {}, cursor: {} },
    pacing: { policy: "priority" },
    routing: [{ kinds: ["tests", "refactor"], executors: ["codex", "cursor"] }, { default: ["cursor"] }],
  }, "/x");
  for (const [id, tools] of Object.entries(lists)) parsed.runners[id] = { ...parsed.runners[id]!, tools };
  return parsed;
}

test("a workflow step runs only on a runner that advertises every need", async () => {
  const tools = withTools({ codex: ["browser"], cursor: ["desktop"] });
  const { ctx, task, deps } = setup();
  deps.loadStrategy = () => tools;
  const status = deps.computeStatus!;
  deps.computeStatus = async (...args) => {
    const st = await status(...args);
    return { ...st, providers: st.providers.map(p => ({ ...p, blockedReason: undefined, blockedUntil: undefined })) };
  };
  updateTask(ctx, task.id, t => {
    t.toolRoute = { needs: ["desktop"], qualified: ["cursor"], missing: [], chosen: null, why: "advertises desktop" };
  });
  const result = await runTask(ctx, task.id, deps);
  expect(result.state).toBe("done");
  expect(result.attempts[0].executor).toBe("cursor");
  expect(result.attempts[0].routing?.why.startsWith("advertises desktop")).toBe(true);
  expect(result.toolRoute).toMatchObject({ chosen: "cursor", missing: [], why: "advertises desktop" });
  const skipped = result.attempts[0].routing?.skipped.find(entry => entry.executor === "codex");
  expect(skipped?.reason).toContain("does not advertise desktop");
});

test("a workflow step with no qualifying runner is not launched", async () => {
  const tools = withTools({ codex: ["browser"], cursor: ["browser"] });
  const { ctx, task, deps } = setup();
  deps.loadStrategy = () => tools;
  let launched = false;
  deps.runAttempt = async () => { launched = true; throw new Error("must not launch"); };
  updateTask(ctx, task.id, t => {
    t.toolRoute = {
      needs: ["tui"], qualified: [], missing: ["tui"], chosen: null,
      why: "No executor advertises tui; report those surfaces as unverified.",
    };
  });
  const result = await runTask(ctx, task.id, deps);
  expect(launched).toBe(false);
  expect(result.state).toBe("failed");
  expect(result.attempts).toHaveLength(0);
  expect(result.result?.report).toContain("No executor advertises tui");
  expect(result.toolRoute?.chosen).toBeNull();
});

test("ordinary routing is unchanged when the task has no tool route", async () => {
  const tools = withTools({ codex: ["browser"], cursor: ["desktop"] });
  const { ctx, task, deps } = setup();
  deps.loadStrategy = () => tools;
  const result = await runTask(ctx, task.id, deps);
  expect(result.attempts[0].routing).toMatchObject({ chosen: "cursor", why: "on pace" });
  expect(result.toolRoute).toBeUndefined();
});

test("managed dispatch drops runners that lack a needed tool", async () => {
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), JSON.stringify({
    planner: "claude-code",
    accounts: {"claude-code": {kind: "claude"}, codex: {kind: "codex"}, tse: {kind: "endpoint", usage: "quota", quota_source: "arkcli"}},
    runners: {
      codex: {max_tasks: 3, tools: ["browser"], models: [{id: "provider/deep", tier: "medium"}]},
      "opencode#tse": {model: "go/t", max_tasks: 3, tools: ["desktop"]},
    },
    pacing: {policy: "priority", order: ["codex", "opencode#tse"], balance: "least-loaded"},
    routing: [{default: ["codex", "opencode#tse"]}],
    dispatch: {steps: [{id: "fixture", capacity: "unknown"}]},
  }));
  const s = loadStrategy(ctx);
  const deps = queueDeps(s);
  const plain = queueTask(ctx, "plain");
  registerWork(ctx, plain.id, {});
  dispatchDatabase(ctx).run("UPDATE work_nodes SET options=json_set(options,'$.delegationEnforcement','cooperative') WHERE task_id=?", [plain.id]);
  expect((await runTask(ctx, plain.id, deps)).attempts[0].executor).toBe("codex");
  const task = queueTask(ctx, "needs desktop");
  registerWork(ctx, task.id, {});
  dispatchDatabase(ctx).run("UPDATE work_nodes SET options=json_set(options,'$.delegationEnforcement','cooperative') WHERE task_id=?", [task.id]);
  updateTask(ctx, task.id, t => {
    t.toolRoute = { needs: ["desktop"], qualified: ["opencode#tse"], missing: [], chosen: null, why: "advertises desktop" };
  });
  const result = await runTask(ctx, task.id, deps);
  expect(result.attempts[0].executor).toBe("opencode#tse");
  expect(result.attempts[0].routing?.why.startsWith("advertises desktop")).toBe(true);
  expect(result.toolRoute?.chosen).toBe("opencode#tse");
}, 15_000);

/** codex and cursor are both ordinary candidates. Desktop lives only on cursor when asked. */
function admissionStrategy(desktop: boolean) {
  const parsed = validateStrategy({
    planner: "claude-code", providers: { "claude-code": {}, codex: {}, cursor: {} },
    pacing: { policy: "priority" },
    routing: [{ default: ["codex", "cursor"] }],
  }, "test");
  parsed.runners.codex = { ...parsed.runners.codex!, tools: ["browser"] };
  parsed.runners.cursor = { ...parsed.runners.cursor!, tools: desktop ? ["desktop"] : ["browser"] };
  return parsed;
}

function queuedNeed(ctx: ReturnType<typeof fakeCtx>, since = 10) {
  const task = queueTask(ctx, "needs desktop");
  updateTask(ctx, task.id, t => {
    t.queue = { reason: "no_slot", since, position: 1 };
    t.toolRoute = { needs: ["desktop"], qualified: ["cursor"], missing: [], chosen: null, why: "advertises desktop" };
  });
  return task;
}

test("queue admission reserves only a runner that advertises every need", async () => {
  const ctx = fakeCtx();
  const strategy = admissionStrategy(true);
  const deps = queueDeps(strategy);
  const task = queuedNeed(ctx);
  const spawned: string[] = [];
  expect(await drainQueue(ctx, (_c, id) => { spawned.push(id); return process.pid; }, deps)).toEqual([task.id]);
  expect(spawned).toEqual([task.id]);
  expect(readTask(ctx, task.id)).toMatchObject({ state: "running", executor: "cursor" });
});

test("a saturated capable runner is not replaced by a free incompatible one", async () => {
  const ctx = fakeCtx();
  const strategy = admissionStrategy(true);
  const deps = queueDeps(strategy);
  const busy = queueTask(ctx, "busy");
  updateTask(ctx, busy.id, t => { t.state = "running"; t.executor = "cursor"; });
  const task = queuedNeed(ctx, 10);
  const spawned: string[] = [];
  const spawn = (_c: unknown, id: string) => { spawned.push(id); return process.pid; };
  expect(await drainQueue(ctx, spawn, deps)).toEqual([]);
  expect(spawned).toEqual([]);
  const waiting = readTask(ctx, task.id)!;
  expect(waiting.state).toBe("queued");
  expect(waiting.executor).toBeUndefined();
  expect(waiting.queue?.since).toBe(10);
  expect(await drainQueue(ctx, spawn, deps)).toEqual([]);
  expect(readTask(ctx, task.id)?.queue?.since).toBe(10);
  expect(spawned).toEqual([]);
});

test("a queued step fails closed when its capable runner loses the tool, even with no free slot", async () => {
  const ctx = fakeCtx();
  let strategy = admissionStrategy(true);
  const deps = queueDeps(strategy);
  deps.loadStrategy = () => strategy;
  for (const id of ["codex", "cursor"]) {
    const busy = queueTask(ctx, id);
    updateTask(ctx, busy.id, t => { t.state = "running"; t.executor = id; });
  }
  const task = queuedNeed(ctx);
  strategy = admissionStrategy(false);
  const spawned: string[] = [];
  expect(await drainQueue(ctx, (_c, id) => { spawned.push(id); return process.pid; }, deps)).toEqual([]);
  expect(spawned).toEqual([]);
  const settled = readTask(ctx, task.id)!;
  expect(settled.state).toBe("failed");
  expect(settled.queue).toBeUndefined();
  expect(settled.toolRoute?.missing).toEqual(["desktop"]);
  expect(settled.result?.report).toContain("desktop");
});

test("an incompatible free runner is not launched after the strategy drops the needed tool", async () => {
  const ctx = fakeCtx();
  let strategy = admissionStrategy(true);
  const deps = queueDeps(strategy);
  deps.loadStrategy = () => strategy;
  const busy = queueTask(ctx, "busy");
  updateTask(ctx, busy.id, t => { t.state = "running"; t.executor = "cursor"; });
  const task = queuedNeed(ctx, 4);
  const spawned: string[] = [];
  const spawn = (_c: unknown, id: string) => { spawned.push(id); return process.pid; };
  expect(await drainQueue(ctx, spawn, deps)).toEqual([]);
  expect(readTask(ctx, task.id)?.queue?.since).toBe(4);
  strategy = admissionStrategy(false);
  expect(await drainQueue(ctx, spawn, deps)).toEqual([]);
  expect(spawned).toEqual([]);
  expect(readTask(ctx, task.id)?.state).toBe("failed");
  expect(readTask(ctx, task.id)?.toolRoute?.missing).toEqual(["desktop"]);
});

/** The first status read still sees `before`; every later strategy read sees `after`. */
function strategyFlipDuringStatus(before: ReturnType<typeof admissionStrategy>, after: ReturnType<typeof admissionStrategy>) {
  let strategy = before;
  const deps = queueDeps(before);
  const compute = deps.computeStatus!;
  deps.loadStrategy = () => strategy;
  deps.computeStatus = async (...args) => {
    const status = await compute(...args);
    strategy = after;
    return status;
  };
  return deps;
}

test("a tool lost during the status read is not reserved from the earlier strategy", async () => {
  const ctx = fakeCtx();
  const deps = strategyFlipDuringStatus(admissionStrategy(true), admissionStrategy(false));
  const task = queuedNeed(ctx);
  const spawned: string[] = [];
  expect(await drainQueue(ctx, (_c, id) => { spawned.push(id); return process.pid; }, deps)).toEqual([]);
  expect(spawned).toEqual([]);
  const settled = readTask(ctx, task.id)!;
  expect(settled.state).toBe("failed");
  expect(settled.executor).toBeUndefined();
  expect(settled.toolRoute?.missing).toEqual(["desktop"]);
  expect(settled.result?.report).toContain("desktop");
});

test("a tool gained during the status read is reserved instead of failing the earlier snapshot", async () => {
  const ctx = fakeCtx();
  const deps = strategyFlipDuringStatus(admissionStrategy(false), admissionStrategy(true));
  const task = queueTask(ctx, "needs desktop");
  const why = "No executor advertises desktop; report those surfaces as unverified.";
  updateTask(ctx, task.id, t => {
    t.queue = { reason: "no_slot", since: 10, position: 1 };
    t.brief = { ...t.brief, goal: `Look\n\n${why}` };
    t.toolRoute = { needs: ["desktop"], qualified: [], missing: ["desktop"], chosen: null, why };
  });
  const spawned: string[] = [];
  expect(await drainQueue(ctx, (_c, id) => { spawned.push(id); return process.pid; }, deps)).toEqual([task.id]);
  expect(spawned).toEqual([task.id]);
  const running = readTask(ctx, task.id)!;
  expect(running.state).toBe("running");
  expect(running.executor).toBe("cursor");
  expect(running.toolRoute).toMatchObject({ qualified: ["cursor"], missing: [], chosen: "cursor", why: "advertises desktop" });
  expect(running.brief.goal).toBe("Look");
});

test("a busy capable runner refreshes a queued step instead of leaving it missing that tool", async () => {
  const ctx = fakeCtx();
  const deps = queueDeps(admissionStrategy(true));
  const busy = queueTask(ctx, "busy");
  updateTask(ctx, busy.id, t => { t.state = "running"; t.executor = "cursor"; });
  const task = queueTask(ctx, "needs desktop");
  const why = "No executor advertises desktop; report those surfaces as unverified.";
  updateTask(ctx, task.id, t => {
    t.queue = { reason: "no_slot", since: 10, position: 1 };
    t.brief = { ...t.brief, goal: `Look\n\n${why}` };
    t.toolRoute = { needs: ["desktop"], qualified: [], missing: ["desktop"], chosen: null, why };
  });
  const spawned: string[] = [];
  expect(await drainQueue(ctx, (_c, id) => { spawned.push(id); return process.pid; }, deps)).toEqual([]);
  expect(spawned).toEqual([]);
  const waiting = readTask(ctx, task.id)!;
  expect(waiting.state).toBe("queued");
  expect(waiting.executor).toBeUndefined();
  expect(waiting.queue?.since).toBe(10);
  expect(waiting.toolRoute).toMatchObject({ qualified: ["cursor"], missing: [], chosen: null, why: "advertises desktop" });
  expect(waiting.brief.goal).toBe("Look");
});

test("a paused queue does not reserve a tool-matched runner", async () => {
  const ctx = fakeCtx();
  pause(ctx, { for: "1h", reason: "test", by: "planner" });
  const deps = queueDeps(admissionStrategy(true));
  const task = queuedNeed(ctx, 7);
  const spawned: string[] = [];
  expect(await drainQueue(ctx, (_c, id) => { spawned.push(id); return process.pid; }, deps)).toEqual([]);
  expect(spawned).toEqual([]);
  expect(readTask(ctx, task.id)).toMatchObject({ state: "queued" });
  expect(readTask(ctx, task.id)?.queue?.since).toBe(7);
  expect(readTask(ctx, task.id)?.executor).toBeUndefined();
});

test("a queued task with no tool route still reserves an ordinary runner", async () => {
  const ctx = fakeCtx();
  const deps = queueDeps(admissionStrategy(true));
  const task = queueTask(ctx, "ordinary");
  updateTask(ctx, task.id, t => { t.queue = { reason: "no_slot", since: 3, position: 1 }; });
  expect(await drainQueue(ctx, () => process.pid, deps)).toEqual([task.id]);
  const executor = readTask(ctx, task.id)?.executor;
  expect(executor === "codex" || executor === "cursor").toBe(true);
});

const HOST_NOTE = "No executor advertises desktop; report those surfaces as unverified.";
const NOTED_GOAL = `work\n\n${HOST_NOTE}`;

interface ToolSet { codex: readonly RunnerEvidenceTool[]; cursor: readonly RunnerEvidenceTool[] }
interface FlightRow {
  name: string;
  surface: "drain" | "runner";
  before: ToolSet;
  after?: ToolSet;
  allowlist: readonly string[] | null;
  goal: string;
  /** Applied inside the status read, before the admission commits. */
  during?: { tools?: boolean; allowlist?: readonly string[] | null; goal?: string };
  /** The allowlisted runner gains the tool after the decision snapshot, inside executor filtering. */
  flipAfterDecision?: boolean;
  expect: { state: TaskState; executor?: string; goal?: string; spawned: boolean };
}

function toolsStrategy(tools: ToolSet) {
  const parsed = validateStrategy({
    planner: "claude-code", providers: { "claude-code": {}, codex: {}, cursor: {} },
    pacing: { policy: "priority" },
    routing: [{ default: ["codex", "cursor"] }],
  }, "test");
  parsed.runners.codex = { ...parsed.runners.codex!, tools: [...tools.codex] };
  parsed.runners.cursor = { ...parsed.runners.cursor!, tools: [...tools.cursor] };
  return parsed;
}

const flightRows: FlightRow[] = [
  {
    name: "allowlisted executor gains the tool during the status read",
    surface: "drain",
    before: { codex: ["browser"], cursor: ["desktop"] },
    after: { codex: ["browser", "desktop"], cursor: ["desktop"] },
    allowlist: ["codex"],
    goal: NOTED_GOAL,
    during: { tools: true },
    expect: { state: "running", executor: "codex", goal: "work", spawned: true },
  },
  {
    name: "capable runner loses the tool during the status read",
    surface: "drain",
    before: { codex: ["browser"], cursor: ["desktop"] },
    after: { codex: ["browser"], cursor: ["browser"] },
    allowlist: null,
    goal: "work",
    during: { tools: true },
    expect: { state: "failed", goal: NOTED_GOAL, spawned: false },
  },
  {
    name: "a tool gained during the status read reserves and drops the host note",
    surface: "drain",
    before: { codex: ["browser"], cursor: ["browser"] },
    after: { codex: ["browser"], cursor: ["desktop"] },
    allowlist: null,
    goal: NOTED_GOAL,
    during: { tools: true },
    expect: { state: "running", executor: "cursor", goal: "work", spawned: true },
  },
  {
    name: "shrinking the allowlist during status does not reserve the runner that lost permission",
    surface: "drain",
    before: { codex: ["browser"], cursor: ["desktop"] },
    allowlist: ["cursor"],
    goal: NOTED_GOAL,
    during: { allowlist: ["codex"] },
    expect: { state: "limit", spawned: false },
  },
  {
    name: "an external brief edit during status is what the reservation binds",
    surface: "drain",
    before: { codex: ["browser"], cursor: ["desktop"] },
    allowlist: null,
    goal: NOTED_GOAL,
    during: { goal: "revised work" },
    expect: { state: "running", executor: "cursor", goal: "revised work", spawned: true },
  },
  {
    name: "tools, allowlist and brief edited together settle from that later basis",
    surface: "drain",
    before: { codex: ["browser"], cursor: ["desktop"] },
    after: { codex: ["browser", "desktop"], cursor: ["desktop"] },
    // Stale allowlist would launch cursor. The later allowlist plus the gained tool launches codex.
    allowlist: ["cursor"],
    goal: NOTED_GOAL,
    during: { tools: true, allowlist: ["codex"], goal: "revised work" },
    expect: { state: "running", executor: "codex", goal: "revised work", spawned: true },
  },
  {
    name: "a tool gained after the decision snapshot is not failed from the earlier allowlist",
    surface: "drain",
    before: { codex: ["browser"], cursor: ["desktop"] },
    after: { codex: ["browser", "desktop"], cursor: ["desktop"] },
    allowlist: ["codex"],
    goal: NOTED_GOAL,
    flipAfterDecision: true,
    expect: { state: "running", executor: "codex", goal: "work", spawned: true },
  },
  {
    name: "a direct runner drops the host note and launches the qualified executor",
    surface: "runner",
    before: { codex: ["browser"], cursor: ["desktop"] },
    allowlist: null,
    goal: NOTED_GOAL,
    expect: { state: "done", executor: "cursor", goal: "work", spawned: true },
  },
  {
    name: "a direct runner keeps the project allowlist when it drops the host note",
    surface: "runner",
    before: { codex: ["browser", "desktop"], cursor: ["desktop"] },
    allowlist: ["codex"],
    goal: NOTED_GOAL,
    expect: { state: "done", executor: "codex", goal: "work", spawned: true },
  },
  {
    name: "a direct runner binds an external brief edit made during status",
    surface: "runner",
    before: { codex: ["browser"], cursor: ["desktop"] },
    allowlist: null,
    goal: NOTED_GOAL,
    during: { goal: "revised work" },
    expect: { state: "done", executor: "cursor", goal: "revised work", spawned: true },
  },
  {
    name: "a direct runner launches an allowlisted executor that gains the tool during status",
    surface: "runner",
    before: { codex: ["browser"], cursor: ["desktop"] },
    after: { codex: ["browser", "desktop"], cursor: ["desktop"] },
    allowlist: ["codex"],
    goal: "work",
    during: { tools: true },
    expect: { state: "done", executor: "codex", goal: "work", spawned: true },
  },
  {
    name: "a direct runner does not fail before status when the only capable executor gains the tool then",
    surface: "runner",
    before: { codex: ["browser"], cursor: ["browser"] },
    after: { codex: ["desktop"], cursor: ["browser"] },
    allowlist: ["codex"],
    goal: "work",
    during: { tools: true },
    expect: { state: "done", executor: "codex", goal: "work", spawned: true },
  },
  {
    name: "a direct runner does not launch an executor that loses the tool during status",
    surface: "runner",
    before: { codex: ["browser"], cursor: ["desktop"] },
    after: { codex: ["browser"], cursor: ["browser"] },
    allowlist: null,
    goal: "work",
    during: { tools: true },
    expect: { state: "failed", goal: NOTED_GOAL, spawned: false },
  },
  {
    name: "a direct runner does not launch an executor removed from the allowlist during status",
    surface: "runner",
    before: { codex: ["browser"], cursor: ["desktop"] },
    allowlist: ["cursor"],
    goal: "work",
    during: { allowlist: ["codex"] },
    expect: { state: "failed", spawned: false },
  },
];

for (const row of flightRows) {
  test(`admission in flight: ${row.name}`, async () => {
    const before = toolsStrategy(row.before);
    const after = toolsStrategy(row.after ?? row.before);
    const ctx = fakeCtx({ home: gitRepo(), run: realRun });
    const repo = await resolveRepo(ctx, ctx.home);
    if (row.allowlist) await writeProjectStrategy(ctx, repo.key, projectReferences(before, row.allowlist), 0);
    const task = queueTask(ctx, row.goal);
    updateTask(ctx, task.id, t => {
      t.queue = { reason: "no_slot", since: 10, position: 1 };
      t.toolRoute = { needs: ["desktop"], qualified: [], missing: ["desktop"], chosen: null, why: HOST_NOTE };
    });
    let strategy = before;
    const deps: RunnerDeps = { ...queueDeps(before), hooks: defaultHooks, loadStrategy: () => strategy };
    const compute = deps.computeStatus!;
    let applied = false;
    deps.computeStatus = async (...args) => {
      const status = await compute(...args);
      if (!applied && row.during) {
        applied = true;
        if (row.during.tools) strategy = after;
        if (row.during.allowlist !== undefined) {
          await writeProjectStrategy(
            ctx, repo.key,
            row.during.allowlist ? projectReferences(after, row.during.allowlist) : null,
            row.allowlist ? 1 : 0,
          );
        }
        if (row.during.goal !== undefined) {
          updateTask(ctx, task.id, t => { t.brief = { ...t.brief, goal: row.during!.goal! }; });
        }
      }
      return status;
    };
    if (row.flipAfterDecision) {
      deps.hooks = {
        ...defaultHooks,
        filterExecutors: async (_ctx, _task, ranked) => {
          strategy = after;
          return ranked;
        },
      };
    }
    const spawned: string[] = [];
    const launched: string[] = [];
    let goalAtLaunch = "";
    const attempt = deps.runAttempt!;
    deps.runAttempt = async (attemptCtx, cfg, record, onSpawn) => {
      launched.push(cfg.id);
      goalAtLaunch = readTask(attemptCtx, task.id)?.brief.goal ?? "";
      return attempt(attemptCtx, cfg, record, onSpawn);
    };
    if (row.surface === "drain") {
      await drainQueue(ctx, (_c, id) => { spawned.push(id); return process.pid; }, deps);
    } else {
      await runTask(ctx, task.id, deps);
    }
    const settled = readTask(ctx, task.id)!;
    expect(settled.state).toBe(row.expect.state);
    if (row.expect.goal !== undefined) expect(settled.brief.goal).toBe(row.expect.goal);
    if (row.expect.executor) expect(settled.executor ?? settled.attempts.at(-1)?.executor).toBe(row.expect.executor);
    else expect(settled.executor).toBeUndefined();
    if (row.expect.spawned && row.expect.executor && settled.toolRoute) {
      expect(settled.toolRoute.chosen).toBe(row.expect.executor);
      expect(settled.toolRoute.missing).toEqual([]);
      expect(settled.toolRoute.qualified).toContain(row.expect.executor);
    }
    if (row.surface === "drain") expect(spawned).toEqual(row.expect.spawned ? [task.id] : []);
    else {
      expect(launched).toEqual(row.expect.spawned && row.expect.executor ? [row.expect.executor] : []);
      if (row.expect.spawned && row.expect.goal !== undefined) expect(goalAtLaunch).toBe(row.expect.goal);
    }
  }, 20_000);
}

test("an account change during status does not reserve the old project selection", async () => {
  const before = toolsStrategy({ codex: ["desktop"], cursor: ["browser"] });
  const after = structuredClone(before);
  const previous = before.runners.codex!.account;
  after.accounts.new = structuredClone(before.accounts[previous]!);
  after.runners.codex = { ...after.runners.codex!, account: "new" };
  const ctx = fakeCtx({ home: gitRepo(), run: realRun });
  const repo = await resolveRepo(ctx, ctx.home);
  await writeProjectStrategy(ctx, repo.key, projectReferences(before, ["codex"]), 0);
  const task = queueTask(ctx, "work");
  updateTask(ctx, task.id, t => {
    t.queue = { reason: "no_slot", since: 10, position: 1 };
    t.toolRoute = { needs: ["desktop"], qualified: ["codex"], missing: [], chosen: null, why: "advertises desktop" };
  });
  let strategy = before;
  const deps = queueDeps(before);
  deps.loadStrategy = () => strategy;
  const compute = deps.computeStatus!;
  deps.computeStatus = async (...args) => {
    const status = await compute(...args);
    strategy = after;
    return status;
  };
  const spawned: string[] = [];
  await drainQueue(ctx, (_c, id) => { spawned.push(id); return process.pid; }, deps);
  const settled = readTask(ctx, task.id)!;
  expect(spawned).toEqual([]);
  expect(settled.state).toBe("limit");
  expect(settled.executor).toBeUndefined();
});

test("managed dispatch admits a runner that gains the needed tool during status", async () => {
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  const document = (desktop: boolean) => JSON.stringify({
    planner: "claude-code",
    accounts: { "claude-code": { kind: "claude" }, codex: { kind: "codex" }, tse: { kind: "endpoint", usage: "quota", quota_source: "arkcli" } },
    runners: {
      codex: { max_tasks: 3, tools: ["browser"], models: [{ id: "provider/deep", tier: "medium" }] },
      "opencode#tse": { model: "go/t", max_tasks: 3, tools: desktop ? ["desktop"] : ["browser"] },
    },
    pacing: { policy: "priority", order: ["codex", "opencode#tse"], balance: "least-loaded" },
    routing: [{ default: ["codex", "opencode#tse"] }],
    dispatch: { steps: [{ id: "fixture", capacity: "unknown" }] },
  });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), document(false));
  let strategy = loadStrategy(ctx);
  const deps = queueDeps(strategy);
  deps.loadStrategy = () => strategy;
  const compute = deps.computeStatus!;
  let flipped = false;
  deps.computeStatus = async (...args) => {
    const status = await compute(...args);
    if (!flipped) {
      flipped = true;
      writeFileSync(join(ctx.pacerHome, "strategy.yaml"), document(true));
      strategy = loadStrategy(ctx);
    }
    return status;
  };
  const task = queueTask(ctx, "needs desktop");
  registerWork(ctx, task.id, {});
  dispatchDatabase(ctx).run("UPDATE work_nodes SET options=json_set(options,'$.delegationEnforcement','cooperative') WHERE task_id=?", [task.id]);
  const why = "No executor advertises desktop; report those surfaces as unverified.";
  updateTask(ctx, task.id, t => {
    t.brief = { ...t.brief, goal: `needs desktop\n\n${why}` };
    t.toolRoute = { needs: ["desktop"], qualified: [], missing: ["desktop"], chosen: null, why };
  });
  const launched: string[] = [];
  deps.runAttempt = async (_ctx, cfg) => {
    launched.push(cfg.id);
    return {
      exec: { code: 0, stdout: "", stderr: "", timedOut: false }, report: "done",
      attempt: { executor: cfg.id, model: null, startedAt: 1, endedAt: 2, exitCode: 0, timedOut: false, limitHit: false, log: "" },
    };
  };
  const result = await runTask(ctx, task.id, deps);
  expect(launched).toEqual(["opencode#tse"]);
  expect(result.state).toBe("done");
  expect(result.toolRoute?.missing).toEqual([]);
  expect(result.toolRoute?.chosen).toBe("opencode#tse");
}, 15_000);
