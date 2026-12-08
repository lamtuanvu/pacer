import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { z } from "zod";
import { fakeCtx, tmpDir } from "./helpers";
import type { Ctx } from "../src/types";
import type { DelegateInput } from "../src/tasks/api";
import { delegate, delegateSchema, parseDelegateBrief } from "../src/tasks/api";
import { OPS } from "../src/api/ops";
import { pause } from "../src/core/pause";
import { retry } from "../src/core/tasks";
import { validateStrategy } from "../src/config/strategy";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { drainQueue } from "../src/tasks/drain";
import { runTask, type RunnerDeps } from "../src/tasks/runner";
import type { TaskRecord } from "../src/tasks/types";
import { addDefinition, getRun, stepsOfRun } from "../src/workflow/store";
import { onTaskSettled, retryFailedStep, skipFailedStep, startRun, type EngineDeps } from "../src/workflow/engine";
import type { WorkflowDef } from "../src/workflow/schema";
import { routeByRunnerTools } from "../src/workflow/tool-route";
import { deriveWorkflowAttention } from "../src/workflow/attention";
import { enqueueWakeup, stepWakeRef } from "../src/workflow/wakeups";
import { runCmd } from "../src/commands/run";
import { eligibility } from "./fixtures/eligibility";
import { defaultHooks } from "../src/classify/hooks";

const runners = [
  { id: "codex", tools: ["browser", "tui"] },
  { id: "cursor", tools: ["desktop"] },
  { id: "plain" },
];

test("routeByRunnerTools matches, partial, none, and leaves empty needs unfiltered", () => {
  const empty = routeByRunnerTools(undefined, runners);
  expect(empty.filtered).toBe(false);
  expect(empty.missing).toEqual([]);
  expect(empty.why).toBe("");
  expect(empty.qualified).toEqual(["codex", "cursor", "plain"]);
  expect(routeByRunnerTools([], runners)).toEqual(empty);

  const match = routeByRunnerTools(["browser"], runners);
  expect(match).toMatchObject({
    filtered: true,
    qualified: ["codex"],
    missing: [],
    why: "advertises browser",
  });

  const partialKept = routeByRunnerTools(["browser", "tui"], runners);
  expect(partialKept.qualified).toEqual(["codex"]);
  expect(partialKept.missing).toEqual([]);

  const partialGap = routeByRunnerTools(["browser", "desktop"], [
    { id: "codex", tools: ["browser"] },
    { id: "cursor", tools: ["browser", "desktop"] },
  ]);
  expect(partialGap.qualified).toEqual(["cursor"]);
  expect(partialGap.missing).toEqual([]);

  const split = routeByRunnerTools(["browser", "desktop"], runners);
  expect(split.qualified).toEqual([]);
  expect(split.missing).toEqual(["browser", "desktop"]);
  expect(split.why).toBe("No executor advertises browser, desktop; report those surfaces as unverified.");

  const none = routeByRunnerTools(["desktop"], [{ id: "codex", tools: ["browser"] }, { id: "plain" }]);
  expect(none.qualified).toEqual([]);
  expect(none.missing).toEqual(["desktop"]);
  expect(none.why).toContain("desktop");
  expect(none.why).toContain("unverified");

  const disabled = routeByRunnerTools(["browser"], [
    { id: "codex", enabled: false, tools: ["browser"] },
    { id: "cursor", tools: ["tui"] },
  ]);
  expect(disabled.qualified).toEqual([]);
  expect(disabled.missing).toEqual(["browser"]);
});

const TOOLS = `planner: codex
accounts:
  codex: {kind: codex}
  cursor: {kind: cursor}
runners:
  codex:
    tools: [browser, tui]
  cursor:
    tools: [desktop]
`;

function writeTools(ctx: Ctx, yaml = TOOLS) {
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), yaml);
}

function recordingDeps() {
  const inputs: DelegateInput[] = [];
  const delegate: EngineDeps["delegate"] = async (ctx, input) => {
    inputs.push(input);
    const task = createTask(ctx, {
      brief: input.brief,
      kind: input.kind ?? null,
      requestedExecutor: null,
      timeoutS: 600,
      ...(input.title !== undefined ? { title: input.title } : {}),
      ...(input.requestId !== undefined ? { requestId: input.requestId } : {}),
    });
    if (input.toolRoute) updateTask(ctx, task.id, t => { t.toolRoute = input.toolRoute; });
    return readTask(ctx, task.id)!;
  };
  const deps: EngineDeps = { delegate, stopTask: () => {} };
  return { deps, inputs };
}

const agent = (needs?: Array<"browser" | "desktop" | "tui">): WorkflowDef => ({
  id: "t/needs",
  version: 1,
  entry: "check",
  steps: {
    check: { type: "agent", kind: "research", prompt: "Look", ...(needs ? { needs } : {}) },
    done: { type: "end" },
  },
  edges: [{ from: "check", to: "done" }],
});

test("an empty needs list does not filter or add the unverified note", async () => {
  const ctx = fakeCtx();
  writeTools(ctx);
  addDefinition(ctx, agent(), "source");
  const { deps, inputs } = recordingDeps();
  await startRun(ctx, { workflow: "t/needs", repo: tmpDir(), brief: "B" }, undefined, deps);
  expect(inputs[0].toolRoute).toBeUndefined();
  expect(inputs[0].brief.goal).not.toContain("unverified");
});

test("a matching needs step names the capable runners and does not ask for unverified", async () => {
  const ctx = fakeCtx();
  writeTools(ctx);
  addDefinition(ctx, agent(["browser"]), "source");
  const { deps, inputs } = recordingDeps();
  const run = await startRun(ctx, { workflow: "t/needs", repo: tmpDir(), brief: "B" }, undefined, deps);
  expect(inputs[0].toolRoute).toMatchObject({
    needs: ["browser"], qualified: ["codex"], missing: [], chosen: null, why: "advertises browser",
  });
  expect(inputs[0].brief.goal).not.toContain("unverified");
  const shown = await runCmd(["show", run.id], ctx);
  expect(shown.out).toContain("routing  none  advertises browser");
  expect(deriveWorkflowAttention(ctx).some(item => item.id.startsWith("missing_tool:"))).toBe(false);
});

test("when no runner has every need, the prompt, run show and attention name the missing tool", async () => {
  const ctx = fakeCtx();
  writeTools(ctx, `planner: codex
accounts:
  codex: {kind: codex}
runners:
  codex:
    tools: [browser]
`);
  addDefinition(ctx, agent(["desktop"]), "source");
  const { deps, inputs } = recordingDeps();
  const run = await startRun(ctx, { workflow: "t/needs", repo: tmpDir(), brief: "B" }, undefined, deps);
  const why = "No executor advertises desktop; report those surfaces as unverified.";
  expect(inputs[0].toolRoute).toMatchObject({ needs: ["desktop"], qualified: [], missing: ["desktop"], chosen: null, why });
  expect(inputs[0].brief.goal).toContain(why);
  const shown = await runCmd(["show", run.id], ctx);
  expect(shown.out).toContain(`routing  none  ${why}`);
  const item = deriveWorkflowAttention(ctx).find(entry => entry.id.startsWith("missing_tool:"));
  expect(item?.title).toContain("desktop");
  expect(item?.detail).toContain(why);
  const step = stepsOfRun(ctx, run.id)[0]!;
  updateTask(ctx, step.taskId!, t => { t.state = "failed"; });
  await onTaskSettled(ctx, step.taskId!, undefined, deps);
  expect(stepsOfRun(ctx, run.id)[0]?.error).toBe(why);
  const failed = deriveWorkflowAttention(ctx).filter(entry => entry.id.startsWith("step_failed:"));
  expect(failed).toHaveLength(0);
  expect(deriveWorkflowAttention(ctx).some(entry => entry.id.startsWith("missing_tool:") && entry.detail.includes("desktop"))).toBe(true);
});

test("a fan-out branch uses the same tool route", async () => {
  const ctx = fakeCtx();
  writeTools(ctx);
  const def: WorkflowDef = {
    id: "t/fan",
    version: 1,
    entry: "check",
    steps: {
      check: {
        type: "fanout",
        branches: ["a"],
        join: "all",
        each: { type: "agent", kind: "review", prompt: "Check {{branch}}", needs: ["browser", "desktop"] },
      },
      done: { type: "end" },
    },
    edges: [{ from: "check", to: "done" }],
  };
  addDefinition(ctx, def, "source");
  const { deps, inputs } = recordingDeps();
  await startRun(ctx, { workflow: "t/fan", repo: tmpDir(), brief: "B" }, undefined, deps);
  expect(inputs[0].toolRoute?.qualified).toEqual([]);
  expect(inputs[0].toolRoute?.missing).toEqual(["browser", "desktop"]);
  expect(inputs[0].brief.goal).toContain("No executor advertises browser, desktop; report those surfaces as unverified.");
});

test("delegate stores the host tool route and the API schema does not", async () => {
  const ctx = fakeCtx();
  pause(ctx, { for: "1h", reason: "test", by: "planner" });
  const toolRoute: NonNullable<TaskRecord["toolRoute"]> = {
    needs: ["browser"], qualified: ["codex"], missing: [], chosen: null, why: "advertises browser",
  };
  const strategy = validateStrategy({ planner: "claude-code", providers: { "claude-code": {}, codex: {} } }, "test");
  const task = await delegate(ctx, {
    brief: { goal: "g", repo: ctx.home },
    workflowStep: true,
    toolRoute,
  }, () => { throw new Error("spawned"); }, strategy);
  expect(readTask(ctx, task.id)?.toolRoute).toEqual(toolRoute);
  expect(readTask(ctx, task.id)?.workflowStep).toBe(true);

  expect(delegateSchema).not.toHaveProperty("toolRoute");
  const supplied = {
    goal: "g", repo: ctx.home,
    toolRoute: { needs: ["desktop"], qualified: ["codex"], missing: [], chosen: "codex", why: "bypass" },
  };
  expect(parseDelegateBrief(supplied, ctx.home)).not.toHaveProperty("toolRoute");
  const parsed = OPS["task.delegate"].params.safeParse(supplied);
  if (parsed.success) expect(parsed.data).not.toHaveProperty("toolRoute");
  else expect(parsed.error.issues.some(issue => issue.path.includes("toolRoute") || /unrecognized|unrecognized_keys/i.test(issue.code))).toBe(true);
  const json = z.toJSONSchema(OPS["task.delegate"].params) as { properties?: Record<string, unknown> };
  expect(json.properties ?? {}).not.toHaveProperty("toolRoute");
});

/** Both runners are ordinary candidates; only cursor advertises desktop. */
function competingStrategy(desktop: boolean) {
  const parsed = validateStrategy({
    planner: "claude-code", providers: { "claude-code": {}, codex: {}, cursor: {} },
    pacing: { policy: "priority" },
    routing: [{ default: ["codex", "cursor"] }],
  }, "test");
  parsed.runners.codex = { ...parsed.runners.codex!, tools: ["browser"] };
  parsed.runners.cursor = { ...parsed.runners.cursor!, tools: desktop ? ["desktop"] : ["browser"] };
  return parsed;
}

function routeRunner(strategy: ReturnType<typeof competingStrategy>): RunnerDeps {
  return {
    loadStrategy: () => strategy,
    hooks: { ...defaultHooks, taskKind: async () => "research" },
    computeStatus: async () => ({
      generatedAt: 0, strategy: "test", planner: "claude-code", mode: "normal", disabled: false, calendarPace: true,
      accounts: [], executors: { ranked: [], excluded: [] },
      providers: Object.keys(strategy.providers).map(id => ({
        id, eligibility: eligibility(), usage: "quota" as const, windows: [], binding: null,
        verdict: "ON_PACE" as const, installed: true, stale: false,
      })),
    }),
    runAttempt: async (_ctx, cfg) => ({
      exec: { code: 0, stdout: "", stderr: "", timedOut: false }, report: "done",
      attempt: { executor: cfg.id, model: null, startedAt: 1, endedAt: 2, exitCode: 0, timedOut: false, limitHit: false, log: "" },
    }),
    verifyRepo: async () => ({ files: "" }),
  };
}

/** The retry's commit must run, or the step is never adopted. */
function committingDelegate(seen: DelegateInput[]): EngineDeps["delegate"] {
  return async (ctx, input) => {
    seen.push(input);
    if (!input.commitWith) {
      const task = createTask(ctx, {
        brief: input.brief, kind: input.kind ?? null, requestedExecutor: input.executor ?? null, timeoutS: 600,
      });
      if (input.toolRoute) updateTask(ctx, task.id, t => { t.toolRoute = input.toolRoute; });
      return readTask(ctx, task.id)!;
    }
    return input.commitWith(() => {
      const task = createTask(ctx, {
        brief: input.brief, kind: input.kind ?? null, requestedExecutor: input.executor ?? null, timeoutS: 600,
      });
      if (input.toolRoute) updateTask(ctx, task.id, t => { t.toolRoute = input.toolRoute; });
      return readTask(ctx, task.id)!;
    });
  };
}

test("task.retry keeps the step's needs and does not run an executor that lacks them", async () => {
  const ctx = fakeCtx();
  writeTools(ctx);
  addDefinition(ctx, agent(["desktop"]), "source");
  const { deps, inputs } = recordingDeps();
  const run = await startRun(ctx, { workflow: "t/needs", repo: tmpDir(), brief: "B" }, undefined, deps);
  const original = stepsOfRun(ctx, run.id)[0]!;
  updateTask(ctx, original.taskId!, t => {
    t.toolRoute = { needs: ["desktop"], qualified: ["codex"], missing: ["tui"], chosen: "codex", why: "stale" };
  });
  const seen: DelegateInput[] = [];
  const { retry: next } = await retry(ctx, original.taskId!, { executor: "codex" }, { delegate: committingDelegate(seen) });
  expect(seen[0]?.toolRoute?.needs).toEqual(["desktop"]);
  expect(seen[0]?.toolRoute?.chosen).toBeNull();
  expect(seen[0]?.toolRoute?.why).not.toBe("stale");
  expect(seen[0]?.toolRoute?.missing).not.toEqual(["tui"]);
  expect(stepsOfRun(ctx, run.id).some(row => row.taskId === next.id && row.status === "running")).toBe(true);
  const launched: string[] = [];
  const strategy = competingStrategy(true);
  const runner = routeRunner(strategy);
  runner.runAttempt = async (_ctx, cfg) => {
    launched.push(cfg.id);
    return {
      exec: { code: 0, stdout: "", stderr: "", timedOut: false }, report: "done",
      attempt: { executor: cfg.id, model: null, startedAt: 1, endedAt: 2, exitCode: 0, timedOut: false, limitHit: false, log: "" },
    };
  };
  const result = await runTask(ctx, next.id, runner);
  expect(launched).toEqual(["cursor"]);
  expect(result.state).toBe("done");
  expect(result.attempts[0]?.executor).toBe("cursor");
  expect(result.toolRoute?.needs).toEqual(["desktop"]);
  expect(inputs[0]?.toolRoute?.needs).toEqual(["desktop"]);
});

test("a retry drops the unverified host note once a runner advertises the tool", async () => {
  const ctx = fakeCtx();
  writeTools(ctx, `planner: codex
accounts:
  codex: {kind: codex}
runners:
  codex:
    tools: [browser]
`);
  addDefinition(ctx, agent(["desktop"]), "source");
  const { deps } = recordingDeps();
  const run = await startRun(ctx, { workflow: "t/needs", repo: tmpDir(), brief: "B" }, undefined, deps);
  const original = stepsOfRun(ctx, run.id)[0]!;
  const why = "No executor advertises desktop; report those surfaces as unverified.";
  const withNote = readTask(ctx, original.taskId!)?.brief.goal ?? "";
  expect(withNote.endsWith(`\n\n${why}`)).toBe(true);
  const withoutNote = withNote.slice(0, -(`\n\n${why}`).length);
  const failed = await runTask(ctx, original.taskId!, routeRunner(competingStrategy(false)));
  expect(failed.state).toBe("failed");
  expect(failed.attempts).toHaveLength(0);
  writeTools(ctx);
  const seen: DelegateInput[] = [];
  const { retry: next } = await retry(ctx, original.taskId!, { executor: "cursor" }, { delegate: committingDelegate(seen) });
  expect(seen[0]?.brief.goal).toBe(withoutNote);
  expect(seen[0]?.toolRoute).toMatchObject({ needs: ["desktop"], missing: [], chosen: null, why: "advertises desktop" });
  expect(seen[0]?.toolRoute?.qualified).toContain("cursor");
  let goalAtAttempt = "";
  const runner = routeRunner(competingStrategy(true));
  runner.runAttempt = async (attemptCtx, cfg) => {
    goalAtAttempt = readTask(attemptCtx, next.id)?.brief.goal ?? "";
    return {
      exec: { code: 0, stdout: "", stderr: "", timedOut: false }, report: "done",
      attempt: { executor: cfg.id, model: null, startedAt: 1, endedAt: 2, exitCode: 0, timedOut: false, limitHit: false, log: "" },
    };
  };
  const result = await runTask(ctx, next.id, runner);
  expect(goalAtAttempt).toBe(withoutNote);
  expect(result.state).toBe("done");
  expect(result.toolRoute).toMatchObject({ chosen: "cursor", missing: [], why: "advertises desktop" });
});

test("a direct start drops the unverified host note and launches once the tool is advertised", async () => {
  const ctx = fakeCtx();
  writeTools(ctx, `planner: codex
accounts:
  codex: {kind: codex}
runners:
  codex:
    tools: [browser]
`);
  addDefinition(ctx, agent(["desktop"]), "source");
  const { deps } = recordingDeps();
  const run = await startRun(ctx, { workflow: "t/needs", repo: tmpDir(), brief: "B" }, undefined, deps);
  const original = stepsOfRun(ctx, run.id)[0]!;
  const why = "No executor advertises desktop; report those surfaces as unverified.";
  const withNote = readTask(ctx, original.taskId!)?.brief.goal ?? "";
  expect(withNote.endsWith(`\n\n${why}`)).toBe(true);
  const withoutNote = withNote.slice(0, -(`\n\n${why}`).length);
  writeTools(ctx);
  let goalAtAttempt = "";
  const launched: string[] = [];
  const runner = routeRunner(competingStrategy(true));
  runner.runAttempt = async (attemptCtx, cfg) => {
    launched.push(cfg.id);
    goalAtAttempt = readTask(attemptCtx, original.taskId!)?.brief.goal ?? "";
    return {
      exec: { code: 0, stdout: "", stderr: "", timedOut: false }, report: "done",
      attempt: { executor: cfg.id, model: null, startedAt: 1, endedAt: 2, exitCode: 0, timedOut: false, limitHit: false, log: "" },
    };
  };
  const result = await runTask(ctx, original.taskId!, runner);
  expect(launched).toEqual(["cursor"]);
  expect(goalAtAttempt).toBe(withoutNote);
  expect(result.state).toBe("done");
  expect(result.attempts).toHaveLength(1);
  expect(result.attempts[0]?.executor).toBe("cursor");
  expect(result.toolRoute).toMatchObject({ chosen: "cursor", missing: [], why: "advertises desktop" });
});

test("a direct runner capacity wait records the restored tool and drops missing-tool attention", async () => {
  const ctx = fakeCtx();
  writeTools(ctx, `planner: codex
accounts:
  codex: {kind: codex}
  cursor: {kind: cursor}
runners:
  codex:
    tools: [browser]
  cursor:
    tools: [browser]
`);
  addDefinition(ctx, agent(["desktop"]), "source");
  const { deps } = recordingDeps();
  const run = await startRun(ctx, { workflow: "t/needs", repo: tmpDir(), brief: "B" }, undefined, deps);
  const step = stepsOfRun(ctx, run.id)[0]!;
  expect(deriveWorkflowAttention(ctx).some(item => item.id.startsWith("missing_tool:"))).toBe(true);
  const busy = createTask(ctx, { brief: { goal: "busy", repo: ctx.home, acceptance: "true" }, kind: "research", requestedExecutor: null, timeoutS: 60 });
  updateTask(ctx, busy.id, t => { t.state = "running"; t.executor = "cursor"; });
  const launched: string[] = [];
  const runner = routeRunner(competingStrategy(true));
  runner.runAttempt = async () => { launched.push("ran"); throw new Error("must not launch"); };
  const result = await runTask(ctx, step.taskId!, runner);
  expect(launched).toEqual([]);
  expect(result.state).toBe("queued");
  expect(result.queue?.reason).toBe("no_slot");
  expect(result.brief.goal).not.toContain("unverified");
  expect(result.toolRoute).toMatchObject({ missing: [], chosen: null, why: "advertises desktop" });
  expect(result.toolRoute?.qualified).toContain("cursor");
  expect(deriveWorkflowAttention(ctx).some(item => item.id.startsWith("missing_tool:"))).toBe(false);
});

test("a queue capacity wait records the restored tool and drops missing-tool attention", async () => {
  const ctx = fakeCtx();
  writeTools(ctx, `planner: codex
accounts:
  codex: {kind: codex}
  cursor: {kind: cursor}
runners:
  codex:
    tools: [browser]
  cursor:
    tools: [browser]
`);
  addDefinition(ctx, agent(["desktop"]), "source");
  const { deps } = recordingDeps();
  const run = await startRun(ctx, { workflow: "t/needs", repo: tmpDir(), brief: "B" }, undefined, deps);
  const step = stepsOfRun(ctx, run.id)[0]!;
  updateTask(ctx, step.taskId!, t => { t.queue = { reason: "no_slot", since: 10, position: 1 }; });
  expect(deriveWorkflowAttention(ctx).some(item => item.id.startsWith("missing_tool:"))).toBe(true);
  const busy = createTask(ctx, { brief: { goal: "busy", repo: ctx.home, acceptance: "true" }, kind: "research", requestedExecutor: null, timeoutS: 60 });
  updateTask(ctx, busy.id, t => { t.state = "running"; t.executor = "cursor"; });
  const spawned: string[] = [];
  await drainQueue(ctx, (_c, id) => { spawned.push(id); return process.pid; }, routeRunner(competingStrategy(true)));
  expect(spawned).toEqual([]);
  const waiting = readTask(ctx, step.taskId!)!;
  expect(waiting.state).toBe("queued");
  expect(waiting.queue?.reason).toBe("no_slot");
  expect(waiting.brief.goal).not.toContain("unverified");
  expect(waiting.toolRoute).toMatchObject({ missing: [], chosen: null, why: "advertises desktop" });
  expect(waiting.toolRoute?.qualified).toContain("cursor");
  expect(deriveWorkflowAttention(ctx).some(item => item.id.startsWith("missing_tool:"))).toBe(false);
});

test("a retry with no qualifying runner is not launched", async () => {
  const ctx = fakeCtx();
  writeTools(ctx, `planner: codex
accounts:
  codex: {kind: codex}
runners:
  codex:
    tools: [browser]
`);
  addDefinition(ctx, agent(["desktop"]), "source");
  const { deps } = recordingDeps();
  const run = await startRun(ctx, { workflow: "t/needs", repo: tmpDir(), brief: "B" }, undefined, deps);
  const original = stepsOfRun(ctx, run.id)[0]!;
  const seen: DelegateInput[] = [];
  const { retry: next } = await retry(ctx, original.taskId!, { executor: "codex" }, { delegate: committingDelegate(seen) });
  expect(seen[0]?.toolRoute?.needs).toEqual(["desktop"]);
  let launched = false;
  const runner = routeRunner(competingStrategy(false));
  runner.runAttempt = async () => { launched = true; throw new Error("must not launch"); };
  const result = await runTask(ctx, next.id, runner);
  expect(launched).toBe(false);
  expect(result.state).toBe("failed");
  expect(result.attempts).toHaveLength(0);
  expect(result.result?.report).toContain("desktop");
  expect(result.toolRoute?.chosen).toBeNull();
});

test("missing-tool attention follows the actionable row, including an open planner wake", async () => {
  const ctx = fakeCtx();
  writeTools(ctx, `planner: codex
accounts:
  codex: {kind: codex}
runners:
  codex:
    tools: [browser]
`);
  addDefinition(ctx, agent(["desktop"]), "source");
  const { deps } = recordingDeps();
  const run = await startRun(ctx, { workflow: "t/needs", repo: tmpDir(), brief: "B" }, undefined, deps);
  const step = stepsOfRun(ctx, run.id)[0]!;
  updateTask(ctx, step.taskId!, t => { t.state = "failed"; });
  await onTaskSettled(ctx, step.taskId!, undefined, deps);
  const failed = stepsOfRun(ctx, run.id)[0]!;
  enqueueWakeup(ctx, {
    runId: run.id, cause: "step_failed",
    ref: stepWakeRef(failed.runId, failed.stepId, failed.attempt, failed.branch),
  });
  const open = deriveWorkflowAttention(ctx).filter(item => item.id.startsWith("missing_tool:"));
  expect(open.map(item => item.id)).toEqual([`missing_tool:${run.id}:check#1`]);
  expect(open[0]?.actions.some(action => action.op === "step.retry")).toBe(true);
  expect(deriveWorkflowAttention(ctx).some(item => item.id.startsWith("step_failed:"))).toBe(false);

  writeTools(ctx);
  await retryFailedStep(ctx, { runId: run.id, stepId: "check", expectRev: getRun(ctx, run.id)!.rev }, undefined, deps);
  const after = deriveWorkflowAttention(ctx).filter(item => item.id.startsWith("missing_tool:"));
  expect(after.some(item => item.id === `missing_tool:${run.id}:check#1`)).toBe(false);
  expect(after.some(item => item.title.includes("desktop"))).toBe(false);
  const current = stepsOfRun(ctx, run.id).find(row => row.attempt === 2);
  expect(current?.status).toBe("running");
  expect(readTask(ctx, current!.taskId!)?.toolRoute?.missing).toEqual([]);
});

test("dismissing a failed fan-out branch drops its missing-tool attention", async () => {
  const ctx = fakeCtx();
  writeTools(ctx, `planner: codex
accounts:
  codex: {kind: codex}
runners:
  codex:
    tools: [browser]
`);
  const def: WorkflowDef = {
    id: "t/fan-dismiss",
    version: 1,
    entry: "check",
    steps: {
      check: {
        type: "fanout",
        branches: ["a", "b"],
        join: "any",
        each: { type: "agent", kind: "review", prompt: "Check {{branch}}", needs: ["desktop"] },
      },
      done: { type: "end" },
    },
    edges: [{ from: "check", to: "done" }],
  };
  addDefinition(ctx, def, "source");
  const { deps } = recordingDeps();
  const run = await startRun(ctx, { workflow: def.id, repo: tmpDir(), brief: "B" }, undefined, deps);
  const branch = stepsOfRun(ctx, run.id).find(row => row.branch === "a")!;
  updateTask(ctx, branch.taskId!, t => { t.state = "failed"; });
  await onTaskSettled(ctx, branch.taskId!, undefined, deps);
  const id = `missing_tool:${run.id}:check#1/a`;
  const item = deriveWorkflowAttention(ctx).find(entry => entry.id === id);
  const skip = item?.actions.find(action => action.op === "step.skip");
  expect(skip?.label).toBe("Dismiss failure");
  expect(skip?.confirm).toContain("The branch stays failed and can no longer be retried.");
  expect(skip?.confirm).toContain("If no other branch succeeds, the run fails.");
  expect(item?.detail).toContain("If dismissed, the branch stays failed and can no longer be retried.");
  await skipFailedStep(ctx, { runId: run.id, stepId: "check", branch: "a", expectRev: getRun(ctx, run.id)!.rev }, undefined, deps);
  const dismissed = stepsOfRun(ctx, run.id).find(row => row.branch === "a");
  expect(dismissed?.status).toBe("failed");
  expect(dismissed?.advancedAt).toEqual(expect.any(Number));
  expect(deriveWorkflowAttention(ctx).some(item => item.id === id)).toBe(false);
  expect(stepsOfRun(ctx, run.id).find(row => row.branch === "b")?.status).toBe("running");
});
