import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { eventsSince, liveSnapshot } from "../src/api/events";
import { publish } from "../src/link/publish";
import { computeStatus } from "../src/engine/status";
import { createTask, updateTask } from "../src/tasks/store";
import { dispatchDatabase } from "../src/dispatch/store";
import { addDefinition, getRun, insertStep, stepsOfRun } from "../src/workflow/store";
import { defaultEngineDeps, startRun } from "../src/workflow/engine";
import type { SpawnRunner } from "../src/tasks/api";
import type { WorkflowDef } from "../src/workflow/schema";
import { buildRustProbe, closeRustProbe, readModelCtx, rustRequest, rustSnapshot } from "./read-model-rust-helpers";
import { tmpDir } from "./helpers";

beforeAll(buildRustProbe, 600_000);
afterAll(closeRustProbe);

function writeStrategy(ctx: ReturnType<typeof readModelCtx>, extra = "") {
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), [
    "planner: claude-code",
    "providers:",
    "  claude-code: {}",
    "  codex: {}",
    "execution:",
    "  local_max_tasks: 4",
    extra,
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

  test("mixed step kinds, an open step question and a crowded window match", async () => {
    const ctx = readModelCtx();
    writeStrategy(ctx, "hosts:\n  box:\n    ssh: box-ssh\n    max_tasks: 1\n");
    const ordinary = createTask(ctx, { brief: { goal: "ordinary", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60 });
    updateTask(ctx, ordinary.id, t => { t.state = "running"; t.executor = "codex"; });
    const marked = createTask(ctx, { brief: { goal: "marked", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60, workflowStep: true });
    const asking = createTask(ctx, { brief: { goal: "step question", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60, workflowStep: true });
    updateTask(ctx, asking.id, t => {
      t.state = "needs_input";
      t.question = { text: "Which name?", at: ctx.now };
    });
    const stepped = createTask(ctx, { brief: { goal: "step row", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60 });
    insertStep(ctx, { runId: "run_mix", stepId: "one", attempt: 1, taskId: stepped.id, status: "running" });
    const child = createTask(ctx, { brief: { goal: "descendant", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60 });
    dispatchDatabase(ctx).query(
      "INSERT INTO work_nodes(task_id, parent_id, root_id, depth, options, dependencies) VALUES (?, ?, ?, 1, '{}', '[]')",
    ).run(child.id, marked.id, marked.id);
    const retry = createTask(ctx, { brief: { goal: "retry", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60 });
    updateTask(ctx, retry.id, t => { t.retryOf = marked.id; t.state = "done"; });
    const live = createTask(ctx, { brief: { goal: "live step", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60, workflowStep: true });
    updateTask(ctx, live.id, t => {
      t.state = "running";
      t.executor = "codex";
      t.attemptStartedAt = ctx.now;
      t.run = { host: "box", dir: "/tmp/run", attempt: 1, executor: "codex", startedAt: ctx.now, mode: "new", workdir: "/tmp/run", logFile: "/tmp/run/log" };
    });
    const { loadStrategy } = await import("../src/config/strategy");
    const statusFn = async (c: typeof ctx) => computeStatus(c, loadStrategy(c));
    const before = await liveSnapshot(ctx, { status: statusFn });
    const beforeRust = await rustSnapshot(ctx, before, { status: statusFn }, 3) as { snapshot: typeof before.snapshot };
    const stepIds = [marked.id, asking.id, stepped.id, child.id, retry.id, live.id];
    for (const id of stepIds) {
      expect(before.snapshot.tasks.find(t => t.id === id)?.runStep).toBe(true);
      expect(beforeRust.snapshot.tasks.find(t => t.id === id)?.runStep).toBe(true);
    }
    expect(before.snapshot.attention.some(item => item.id === `question:${asking.id}`)).toBe(true);
    expect(beforeRust.snapshot.attention.map(item => item.id).sort()).toEqual(before.snapshot.attention.map(item => item.id).sort());
    const listed = await callOp(ctx, "task.list", {}) as { tasks: { id: string }[] };
    const rustListed = await rustRequest(ctx, { op: "task_list" }) as { tasks: { id: string }[] };
    expect(rustListed.tasks.map(t => t.id)).toEqual(listed.tasks.map(t => t.id));
    expect(listed.tasks.map(t => t.id)).toEqual([ordinary.id]);
    for (let i = 0; i < 201; i++) {
      ctx.now += 1;
      const queued = createTask(ctx, { brief: { goal: `queued ${i}`, repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60, workflowStep: true });
      updateTask(ctx, queued.id, t => { t.state = "queued"; });
    }
    const ts = await liveSnapshot(ctx, { status: statusFn });
    const rust = await rustSnapshot(ctx, ts, { status: statusFn }, 3) as { snapshot: typeof ts.snapshot };
    expect(ts.snapshot.tasks.find(t => t.id === asking.id)?.runStep).toBe(true);
    expect(ts.snapshot.tasks.find(t => t.id === live.id)?.runStep).toBe(true);
    expect(rust.snapshot.tasks.find(t => t.id === live.id)?.runStep).toBe(true);
    expect(ts.snapshot.tasks.some(t => t.id === ordinary.id && !t.runStep)).toBe(true);
    expect(rust.snapshot.tasks.map(t => t.id).sort()).toEqual(ts.snapshot.tasks.map(t => t.id).sort());
    expect(ts.snapshot.attention.some(item => item.id === `question:${asking.id}`)).toBe(true);
    expect(rust.snapshot.attention.map(item => item.id).sort()).toEqual(ts.snapshot.attention.map(item => item.id).sort());
    expect(ts.snapshot.machine.used).toBe(1);
    expect(rust.snapshot.machine.used).toBe(ts.snapshot.machine.used);
    expect(ts.snapshot.hosts.find(host => host.alias === "box")?.running).toBe(1);
    expect(rust.snapshot.hosts.find(host => host.alias === "box")?.running).toBe(1);
    expect(ts.snapshot.counts.running).toBe(1);
    expect(rust.snapshot.counts.running).toBe(1);

    const toStop = createTask(ctx, { brief: { goal: "stop me", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60, workflowStep: true });
    updateTask(ctx, toStop.id, t => { t.state = "queued"; });
    const { readTask } = await import("../src/tasks/store");
    await callOp(ctx, "task.stop", { id: toStop.id, expect_rev: readTask(ctx, toStop.id)!.rev });
    await publish(ctx, [{ type: "task", data: { id: toStop.id, state: "stopped", goal: "stop me", executor: null, backend: null, worktree: null, updatedAt: ctx.now } }]);
    const tsEvents = eventsSince(ctx, 0, 3).events.filter(event => event.type === "task" && (event.data as { id?: string }).id === toStop.id);
    const rustEvents = await rustRequest(ctx, { op: "events", since: 0, protocol: 3 }) as { events: { type: string; data: { id?: string; runStep?: boolean; state?: string } }[] };
    const rustStop = rustEvents.events.filter(event => event.type === "task" && event.data.id === toStop.id);
    expect(tsEvents.at(-1) && (tsEvents.at(-1)!.data as { runStep?: boolean }).runStep).toBe(true);
    expect(rustStop.at(-1)?.data.runStep).toBe(true);
    expect((tsEvents.at(-1)!.data as { state?: string }).state).toBe(rustStop.at(-1)?.data.state);
  });
});
