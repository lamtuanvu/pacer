import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, tmpDir } from "./helpers";
import type { Ctx } from "../src/types";
import type { DelegateInput } from "../src/tasks/api";
import { delegate } from "../src/tasks/api";
import { pause } from "../src/core/pause";
import { validateStrategy } from "../src/config/strategy";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import type { TaskRecord } from "../src/tasks/types";
import { addDefinition, stepsOfRun } from "../src/workflow/store";
import { onTaskSettled, startRun, type EngineDeps } from "../src/workflow/engine";
import type { WorkflowDef } from "../src/workflow/schema";
import { routeByRunnerTools } from "../src/workflow/tool-route";
import { deriveWorkflowAttention } from "../src/workflow/attention";
import { runCmd } from "../src/commands/run";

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
});
