import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { liveSnapshot } from "../src/api/events";
import { computeStatus } from "../src/engine/status";
import { createTask, updateTask } from "../src/tasks/store";
import { addDefinition, getRun, stepsOfRun } from "../src/workflow/store";
import { defaultEngineDeps, startRun } from "../src/workflow/engine";
import type { SpawnRunner } from "../src/tasks/api";
import type { WorkflowDef } from "../src/workflow/schema";
import { buildRustProbe, closeRustProbe, readModelCtx, rustRequest, rustSnapshot } from "./read-model-rust-helpers";
import { tmpDir } from "./helpers";

beforeAll(buildRustProbe, 600_000);
afterAll(closeRustProbe);

function writeStrategy(ctx: ReturnType<typeof readModelCtx>) {
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), [
    "planner: claude-code",
    "providers:",
    "  claude-code: {}",
    "  codex: {}",
    "execution:",
    "  local_max_tasks: 4",
    "",
  ].join("\n"));
}

const chain: WorkflowDef = {
  id: "t/c3-rust-parity",
  version: 1,
  steps: {
    one: { type: "agent", kind: "research", prompt: "One" },
    done: { type: "end" },
  },
  edges: [{ from: "one", to: "done" }],
  entry: "one",
};

describe("I10: TS-vs-Rust parity with workflow-root + orchestrate", () => {
  test("snapshot.machine.used and task.list page/next match", async () => {
    const ctx = readModelCtx();
    writeStrategy(ctx);
    addDefinition(ctx, chain, "source");
    const spawn: SpawnRunner = () => 1;
    const run = await startRun(ctx, { workflow: chain.id, repo: tmpDir(), brief: "B" }, spawn, defaultEngineDeps);
    const rootId = getRun(ctx, run.id)!.rootTaskId!;

    const orch = createTask(ctx, {
      brief: { goal: "orch parity", repo: tmpDir() },
      kind: "orchestrate",
      requestedExecutor: null,
      timeoutS: 60,
    });
    updateTask(ctx, orch.id, t => { t.state = "running"; t.executor = "claude-code"; });

    const ordinary = createTask(ctx, {
      brief: { goal: "ordinary parity", repo: tmpDir() },
      kind: "research",
      requestedExecutor: null,
      timeoutS: 60,
    });
    updateTask(ctx, ordinary.id, t => { t.state = "running"; t.executor = "codex"; });

    const { loadStrategy } = await import("../src/config/strategy");
    const statusFn = async (c: typeof ctx) => computeStatus(c, loadStrategy(c));
    const ts = await liveSnapshot(ctx, { status: statusFn });
    const stepIds = stepsOfRun(ctx, run.id).flatMap(step => step.taskId ? [step.taskId] : []);
    expect(stepIds.length).toBeGreaterThan(0);
    expect(ts.snapshot.tasks.every(t => t.kind !== "workflow-root" && t.kind !== "orchestrate")).toBe(true);
    expect(ts.snapshot.tasks.some(t => t.id === rootId)).toBe(false);
    expect(ts.snapshot.tasks.some(t => t.id === ordinary.id)).toBe(true);
    for (const id of stepIds) {
      const row = ts.snapshot.tasks.find(t => t.id === id);
      expect(row?.runStep).toBe(true);
    }
    expect(ts.snapshot.machine.used).toBeGreaterThanOrEqual(2);

    const rust = await rustSnapshot(ctx, ts, { status: statusFn }, 3) as {
      snapshot: {
        machine: { used: number };
        counts: { running: number; queued: number };
        attention: { id: string }[];
        tasks: { id: string; kind?: string | null; runStep?: boolean }[];
      };
    };
    expect(rust.snapshot.machine.used).toBe(ts.snapshot.machine.used);
    expect(rust.snapshot.counts.running).toBe(ts.snapshot.counts.running);
    expect(rust.snapshot.counts.queued).toBe(ts.snapshot.counts.queued);
    expect(rust.snapshot.attention.map(item => item.id).sort()).toEqual(ts.snapshot.attention.map(item => item.id).sort());
    expect(rust.snapshot.tasks.every(t => t.kind !== "workflow-root" && t.kind !== "orchestrate")).toBe(true);
    expect(rust.snapshot.tasks.map(t => t.id).sort()).toEqual(ts.snapshot.tasks.map(t => t.id).sort());
    expect(rust.snapshot.tasks.filter(t => t.runStep).map(t => t.id).sort()).toEqual(
      ts.snapshot.tasks.filter(t => t.runStep).map(t => t.id).sort(),
    );

    const list = (await callOp(ctx, "task.list", { limit: 50 })) as {
      tasks: { id: string; kind?: string | null }[];
      next: string | null;
    };
    expect(list.tasks.every(t => t.kind !== "workflow-root" && t.kind !== "orchestrate")).toBe(true);
    expect(list.tasks.some(t => t.id === rootId)).toBe(false);
    expect(list.tasks.some(t => t.id === orch.id)).toBe(false);
    expect(list.tasks.some(t => t.id === ordinary.id)).toBe(true);
    const rustList = await rustRequest(ctx, { op: "task_list", limit: 50 }) as { tasks: { id: string; runStep?: boolean }[]; next: string | null };
    expect(rustList.tasks.map(t => t.id)).toEqual(list.tasks.map(t => t.id));
    expect(rustList.next).toBe(list.next);
    const opted = await callOp(ctx, "task.list", { limit: 50, include_run_steps: true }) as { tasks: { id: string; runStep?: boolean }[]; next: string | null };
    const rustOpted = await rustRequest(ctx, { op: "task_list", limit: 50, include_run_steps: true }) as { tasks: { id: string; runStep?: boolean }[]; next: string | null };
    expect(rustOpted.tasks.map(t => t.id)).toEqual(opted.tasks.map(t => t.id));
    expect(rustOpted.next).toBe(opted.next);
    for (const id of stepIds) {
      expect(opted.tasks.find(t => t.id === id)?.runStep).toBe(true);
      expect(rustOpted.tasks.find(t => t.id === id)?.runStep).toBe(true);
    }
    const rejected = await rustRequest(ctx, { op: "v2_params", name: "task.list", params: { include_run_steps: true } }) as { error?: string };
    expect(rejected.error).toBe('params: Unrecognized key: "include_run_steps"');
  });

  test("task.list page/next match after a page of hidden steps", async () => {
    const ctx = readModelCtx();
    writeStrategy(ctx);
    const ordinary = createTask(ctx, { brief: { goal: "ordinary", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60 });
    for (let i = 0; i < 21; i++) {
      ctx.now += 1;
      createTask(ctx, { brief: { goal: `step ${i}`, repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60, workflowStep: true });
    }
    const ts = await callOp(ctx, "task.list", { limit: 20 }) as { tasks: { id: string }[]; next: string | null };
    const rust = await rustRequest(ctx, { op: "task_list", limit: 20 }) as { tasks: { id: string }[]; next: string | null };
    expect(ts.tasks.map(t => t.id)).toContain(ordinary.id);
    expect(rust.tasks.map(t => t.id)).toEqual(ts.tasks.map(t => t.id));
    expect(rust.next).toBe(ts.next);
    const opted = await callOp(ctx, "task.list", { limit: 5, include_run_steps: true }) as { tasks: { id: string; runStep?: boolean }[]; next: string | null };
    const rustOpted = await rustRequest(ctx, { op: "task_list", limit: 5, include_run_steps: true }) as { tasks: { id: string; runStep?: boolean }[]; next: string | null };
    expect(rustOpted.tasks.map(t => t.id)).toEqual(opted.tasks.map(t => t.id));
    expect(rustOpted.next).toBe(opted.next);
    expect(opted.tasks.every(t => t.runStep)).toBe(true);
  });
});
