import { describe, expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { eventsSince, liveSnapshot } from "../src/api/events";
import { v2OpJsonSchemas, v2Params } from "../src/api/v2-compat";
import { publish } from "../src/link/publish";
import { main } from "../src/cli";
import { listWork } from "../src/dispatch/work";
import { dispatchDatabase } from "../src/dispatch/store";
import { taskMessageEvents } from "../src/messaging/publish";
import { upsertLiveness } from "../src/messaging/liveness-store";
import { createTask, updateTask } from "../src/tasks/store";
import { executionWaves } from "../src/view-model/run-board";
import { needsYou, running } from "../src/view-model/selectors";
import { tasksScreenTree } from "../src/view-model/task-tree";
import { executorName, executorOf } from "../app/src/screens/runs/live-board-model";
import { queryRevision } from "../app/src/screens/task-shared";
import { reduceStore, initialState } from "../app/src/data/store";
import { snapshotItems } from "../app/src/model/command-search";
import { taskCounts } from "../app/src/model/tasks";
import type { RunDetail, RunStepRow } from "../src/dashboard/screens/types";
import type { SnapshotV3 } from "../src/api/read-model/types";
import type { ClientSnapshot } from "../src/view-model/snapshot";
import { fakeCtx, tmpDir } from "./helpers";

function clientOf(snapshot: SnapshotV3): ClientSnapshot {
  return { ...snapshot, v: 1, budget: null, alerts: [], console: null };
}

function writeStrategy(ctx: ReturnType<typeof fakeCtx>, extra = "") {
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

function task(ctx: ReturnType<typeof fakeCtx>, goal: string, workflowStep = false) {
  return createTask(ctx, {
    brief: { goal, repo: tmpDir() },
    kind: "research",
    requestedExecutor: null,
    timeoutS: 60,
    ...(workflowStep ? { workflowStep: true } : {}),
  });
}

describe("ordinary surfaces hide run steps; snapshot keeps them marked", () => {
  test("Tasks screen tree drops step work rows and marked snapshot tasks", async () => {
    const ctx = fakeCtx();
    writeStrategy(ctx);
    const ordinary = task(ctx, "ordinary");
    const step = task(ctx, "workflow step", true);
    dispatchDatabase(ctx).query(
      "INSERT INTO work_nodes(task_id, parent_id, root_id, depth, options, dependencies) VALUES (?, NULL, ?, 0, '{}', '[]')",
    ).run(step.id, step.id);
    updateTask(ctx, ordinary.id, t => { t.state = "running"; t.executor = "codex"; });
    const snap = (await liveSnapshot(ctx)).snapshot;
    const work = listWork(ctx, { relation: "all", limit: 50 });
    expect(work.tasks.map(row => row.id)).toContain(step.id);
    expect(work.tasks.find(row => row.id === step.id)?.runStep).toBe(true);
    const nodes = tasksScreenTree(clientOf(snap), work.tasks, [], { repo: null }, ctx.now);
    const ids = nodes.flatMap(node => [node.id, ...node.children.map(child => child.id)]);
    expect(ids).toContain(ordinary.id);
    expect(ids).not.toContain(step.id);
  });

  test("Tasks screen drops the workflow engine root and its step child, and keeps an ordinary child", async () => {
    const ctx = fakeCtx();
    writeStrategy(ctx);
    const ordinary = task(ctx, "ordinary root");
    const child = task(ctx, "ordinary child");
    const root = createTask(ctx, { brief: { goal: "workflow engine root", repo: tmpDir() }, kind: "workflow-root", requestedExecutor: null, timeoutS: 60 });
    const step = task(ctx, "run step", true);
    const link = (id: string, parent: string | null, rootId: string, depth: number) => {
      dispatchDatabase(ctx).query(
        "INSERT INTO work_nodes(task_id, parent_id, root_id, depth, options, dependencies) VALUES (?, ?, ?, ?, '{}', '[]')",
      ).run(id, parent, rootId, depth);
    };
    link(ordinary.id, null, ordinary.id, 0);
    link(child.id, ordinary.id, ordinary.id, 1);
    link(root.id, null, root.id, 0);
    link(step.id, root.id, root.id, 1);
    updateTask(ctx, ordinary.id, t => { t.state = "running"; t.executor = "codex"; });
    const page = listWork(ctx, { relation: "all", limit: 20, excludeRunSteps: true });
    expect(page.tasks.map(row => row.id).sort()).toEqual([ordinary.id, child.id].sort());
    expect(page.tasks.every(row => !row.runStep && !row.engineOwned)).toBe(true);
    const open = listWork(ctx, { relation: "all", limit: 20 });
    expect(open.tasks.map(row => row.id)).toContain(root.id);
    expect(open.tasks.find(row => row.id === root.id)?.engineOwned).toBe(true);
    const snap = (await liveSnapshot(ctx)).snapshot;
    const nodes = tasksScreenTree(clientOf(snap), page.tasks, [], { repo: null }, ctx.now);
    expect(nodes.map(node => node.id)).toEqual([ordinary.id]);
    expect(nodes[0]?.children.map(node => node.id)).toEqual([child.id]);
    expect(nodes.flatMap(node => [node.id, ...node.children.map(childNode => childNode.id)])).not.toContain(root.id);
    expect(nodes.flatMap(node => [node.id, ...node.children.map(childNode => childNode.id)])).not.toContain(step.id);
  });

  test("dispatch.list exclude_run_steps pages past a full page of step rows", () => {
    const ctx = fakeCtx();
    writeStrategy(ctx);
    const ordinary = task(ctx, "ordinary root");
    dispatchDatabase(ctx).query(
      "INSERT INTO work_nodes(task_id, parent_id, root_id, depth, options, dependencies) VALUES (?, NULL, ?, 0, '{}', '[]')",
    ).run(ordinary.id, ordinary.id);
    for (let i = 0; i < 25; i++) {
      ctx.now += 1;
      const step = task(ctx, `step ${i}`, true);
      dispatchDatabase(ctx).query(
        "INSERT INTO work_nodes(task_id, parent_id, root_id, depth, options, dependencies) VALUES (?, NULL, ?, 0, '{}', '[]')",
      ).run(step.id, step.id);
    }
    const page = listWork(ctx, { relation: "all", limit: 20, excludeRunSteps: true });
    expect(page.tasks.map(row => row.id)).toContain(ordinary.id);
    expect(page.tasks.every(row => !row.runStep)).toBe(true);
  });

  test("snapshot keeps a running step's executor and stalled liveness for the run view", async () => {
    const ctx = fakeCtx();
    writeStrategy(ctx);
    const step = task(ctx, "running step", true);
    updateTask(ctx, step.id, t => { t.state = "running"; t.executor = "codex"; });
    upsertLiveness(ctx, {
      node: `task:${step.id}`, reason: "no_progress", since: ctx.now - 30, attempts: 1, nudges: 0,
      nextAt: ctx.now + 30, progressMark: null, stalledAt: ctx.now - 10, escalatedAt: null,
    });
    const snap = await liveSnapshot(ctx);
    const row = snap.snapshot.tasks.find(t => t.id === step.id);
    expect(row?.runStep).toBe(true);
    expect(row?.executor).toBe("codex");
    expect(row?.liveness?.stalled).toBe(true);
    expect(executorOf(step.id, snap.snapshot.tasks)).toBe("codex");
    expect(executorName(executorOf(step.id, snap.snapshot.tasks))).not.toBe("An executor");
    const waves = executionWaves({
      detail: {
        run: { id: "run_step" },
        steps: [{ stepId: "one", status: "running", attempt: 1, startedAt: 1, taskId: step.id } as RunStepRow],
      } as RunDetail,
      liveness: new Map(snap.snapshot.tasks.flatMap(t => t.liveness ? [[t.id, t.liveness] as const] : [])),
    });
    expect(waves?.waves[0]?.steps[0]?.liveness?.stalled).toBe(true);
    expect(snap.snapshot.counts.running).toBe(0);
  });

  test("CLI hides steps before the page limit, including the opt-in path past engine-owned rows", async () => {
    const ctx = fakeCtx();
    writeStrategy(ctx);
    const ordinary = task(ctx, "older ordinary");
    const step = task(ctx, "older step", true);
    for (let i = 0; i < 21; i++) {
      ctx.now += 1;
      task(ctx, `newer step ${i}`, true);
    }
    const hidden = await main(["tasks", "--json"], ctx);
    const hiddenIds = (JSON.parse(hidden.out) as { task_id: string }[]).map(row => row.task_id);
    expect(hiddenIds).toContain(ordinary.id);
    expect(hiddenIds).not.toContain(step.id);

    const ctx2 = fakeCtx();
    writeStrategy(ctx2);
    const kept = task(ctx2, "kept step", true);
    for (let i = 0; i < 21; i++) {
      ctx2.now += 1;
      createTask(ctx2, { brief: { goal: `root ${i}`, repo: tmpDir() }, kind: "workflow-root", requestedExecutor: null, timeoutS: 60 });
    }
    const opted = await main(["tasks", "--json", "--include-run-steps"], ctx2);
    const optedIds = (JSON.parse(opted.out) as { task_id: string }[]).map(row => row.task_id);
    expect(optedIds).toEqual([kept.id]);
  });

  test("replayed task events keep the run-step marker and refresh an open step", async () => {
    const ctx = fakeCtx();
    writeStrategy(ctx);
    const step = task(ctx, "plain step", true);
    updateTask(ctx, step.id, t => { t.state = "queued"; });
    await publish(ctx, [{ type: "task", data: { id: step.id, state: "queued", goal: "plain step", executor: null, backend: null, worktree: null, updatedAt: ctx.now } }]);
    const batch = eventsSince(ctx, 0, 3);
    const event = batch.events.find(item => item.type === "task" && (item.data as { id?: string }).id === step.id);
    expect(event).toBeDefined();
    expect((event!.data as { runStep?: boolean }).runStep).toBe(true);
    const messages = taskMessageEvents(ctx, step.id);
    expect(messages.some(item => item.type === "task")).toBe(true);

    const snap = await liveSnapshot(ctx);
    let state = reduceStore(initialState(), { type: "hello", hello: { protocol: "3.0.0", pacer: "0", ops: [], events: ["attention", "task"] } as never });
    state = reduceStore(state, { type: "snapshot", snapshot: snap.snapshot as never });
    const before = queryRevision(state, "task.get", { id: step.id });
    updateTask(ctx, step.id, t => { t.state = "needs_input"; t.question = { text: "Which name?", at: ctx.now }; });
    await publish(ctx, [{ type: "task", data: { id: step.id, state: "needs_input", goal: "plain step", executor: null, backend: null, worktree: null, updatedAt: ctx.now } }]);
    const replay = eventsSince(ctx, 0, 3);
    const changed = replay.events.filter(item => item.type === "task" && (item.data as { id?: string }).id === step.id).at(-1);
    expect((changed!.data as { runStep?: boolean; state?: string }).runStep).toBe(true);
    expect((changed!.data as { state?: string }).state).toBe("needs_input");
    state = reduceStore(state, { type: "event", event: changed! });
    expect(queryRevision(state, "task.get", { id: step.id })).not.toBe(before);
    const reduced = state.snapshot!.tasks.find(t => t.id === step.id);
    expect(reduced?.runStep).toBe(true);
    expect(reduced?.state).toBe("needs_input");
    const next = await liveSnapshot(ctx);
    expect(needsYou(clientOf(next.snapshot), { repo: null }).some(item => item.id === `question:${step.id}`)).toBe(true);
    const tree = tasksScreenTree(clientOf(next.snapshot), [], [], { repo: null }, ctx.now);
    expect(tree.flatMap(node => [node.id, ...node.children.map(child => child.id)])).not.toContain(step.id);
    const listed = clientOf(next.snapshot);
    expect(running({ ...listed, tasks: listed.tasks.map(t => t.id === step.id ? { ...t, state: "running" } : t) }, { repo: null }).some(t => t.id === step.id)).toBe(false);
  });

  test("a full page of newer queued steps does not drop the ordinary task, the live step, or capacity", async () => {
    const ctx = fakeCtx();
    writeStrategy(ctx, "hosts:\n  box:\n    ssh: box-ssh\n    max_tasks: 1\n");
    const ordinary = task(ctx, "ordinary local");
    updateTask(ctx, ordinary.id, t => { t.state = "running"; t.executor = "codex"; });
    const step = task(ctx, "live remote step", true);
    updateTask(ctx, step.id, t => {
      t.state = "running";
      t.executor = "codex";
      t.attemptStartedAt = ctx.now;
      t.run = { host: "box", dir: "/tmp/run", attempt: 1, executor: "codex", startedAt: ctx.now, mode: "new", workdir: "/tmp/run", logFile: "/tmp/run/log" };
    });
    for (let i = 0; i < 201; i++) {
      ctx.now += 1;
      const queued = task(ctx, `queued step ${i}`, true);
      updateTask(ctx, queued.id, t => { t.state = "queued"; });
    }
    const snap = await liveSnapshot(ctx);
    const tasks = snap.snapshot.tasks;
    expect(tasks.some(t => t.id === ordinary.id && !t.runStep)).toBe(true);
    const live = tasks.find(t => t.id === step.id);
    expect(live?.runStep).toBe(true);
    expect(live?.executor).toBe("codex");
    expect(live?.host).toBe("box");
    expect(tasks.filter(t => t.runStep && t.state === "queued")).toHaveLength(200);
    expect(snap.snapshot.counts.running).toBe(1);
    expect(snap.snapshot.machine.used).toBe(1);
    expect(snap.snapshot.hosts.find(host => host.alias === "box")?.running).toBe(1);
    expect(executorOf(step.id, tasks)).toBe("codex");
    expect(executorName(executorOf(step.id, tasks))).not.toBe("An executor");
    expect(running(clientOf(snap.snapshot), { repo: null }).map(t => t.id)).toEqual([ordinary.id]);

    const queuedRows = Array.from({ length: 200 }, (_, i) => ({ id: `q-${i}`, state: "queued", runStep: true as const, updatedAt: 500 + i, goal: "q", executor: null, backend: null, worktree: null }));
    const seed = [
      ...queuedRows,
      { id: step.id, state: "running", runStep: true as const, executor: "codex", host: "box", updatedAt: 2, goal: "live", backend: null, worktree: null },
      { id: ordinary.id, state: "running", executor: "codex", updatedAt: 1, goal: "ordinary", backend: null, worktree: null },
    ];
    let state = reduceStore(initialState(), { type: "hello", hello: { protocol: "3.0.0", pacer: "0", ops: [], events: ["attention", "task"] } as never });
    state = reduceStore(state, { type: "snapshot", snapshot: { tasks: seed, seq: 1, at: 1 } as never });
    state = reduceStore(state, { type: "event", event: { seq: 2, at: 2, type: "task", data: { id: "q-new", state: "queued", runStep: true, updatedAt: 900, goal: "newer", executor: null, backend: null, worktree: null } } });
    const kept = state.snapshot!.tasks.map(t => t.id);
    expect(kept).toContain(ordinary.id);
    expect(kept).toContain(step.id);
    expect(kept).toContain("q-new");
    expect(kept.filter(id => id.startsWith("q-"))).toHaveLength(200);
  });

  test("host slot counts include a remote step while ordinary running counts do not", async () => {
    const ctx = fakeCtx();
    writeStrategy(ctx, "hosts:\n  box:\n    ssh: box-ssh\n    max_tasks: 1\n");
    const step = task(ctx, "remote step", true);
    updateTask(ctx, step.id, t => {
      t.state = "running";
      t.executor = "codex";
      t.run = { host: "box", dir: "/tmp/run", attempt: 1, executor: "codex", startedAt: ctx.now, mode: "new", workdir: "/tmp/run", logFile: "/tmp/run/log" };
    });
    const snap = await liveSnapshot(ctx);
    expect(snap.snapshot.hosts.find(host => host.alias === "box")?.running).toBe(1);
    expect(snap.snapshot.counts.running).toBe(0);
    expect(snap.snapshot.machine.used).toBe(0);
    const client = clientOf(snap.snapshot);
    expect(taskCounts(client).running).toBe(0);
    expect(snapshotItems(client, ctx.now).some(item => item.id === `task:${step.id}`)).toBe(false);
  });

  test("v2 rejects include_run_steps and drops it from the frozen schema", () => {
    expect(() => v2Params("task.list", { include_run_steps: true })).toThrow('Unrecognized key: "include_run_steps"');
    expect(() => v2Params("task.list", { q: "a", include_run_steps: true })).toThrow('Unrecognized key: "q"');
    const schema = v2OpJsonSchemas()["task.list"]!.params as { properties: Record<string, unknown> };
    expect(schema.properties.include_run_steps).toBeUndefined();
    expect(schema.properties.q).toBeUndefined();
  });
});
