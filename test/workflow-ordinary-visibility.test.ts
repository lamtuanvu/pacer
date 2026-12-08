import { afterAll, describe, expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { childEnv } from "./child-env";
import { callOp } from "../src/api/ops";
import { eventsSince, liveSnapshot } from "../src/api/events";
import { listWork } from "../src/dispatch/work";
import { dispatchDatabase } from "../src/dispatch/store";
import { taskData } from "../src/link/pump";
import { publish } from "../src/link/publish";
import { clearLiveness, upsertLiveness } from "../src/messaging/liveness-store";
import { createTask, readTask, taskDatabase, updateTask } from "../src/tasks/store";
import { executionWaves } from "../src/view-model/run-board";
import { tasksScreenTree } from "../src/view-model/task-tree";
import type { RunDetail, RunStepRow } from "../src/dashboard/screens/types";
import { ordinaryVisibility } from "../src/workflow/ordinary-visibility";
import { ordinaryPanelTasks } from "../app/src/shell/panels/WorkPanels";
import { initialState, reduceStore } from "../app/src/data/store";
import { buildRustProbe, closeRustProbe, rustRequest } from "./read-model-rust-helpers";
import { fakeCtx, tmpDir } from "./helpers";
import type { Ctx } from "../src/types";

afterAll(() => closeRustProbe());

function writeStrategy(ctx: Ctx) {
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders:\n  claude-code: {}\n");
}

function hello(state = initialState()) {
  return reduceStore(state, { type: "hello", hello: { protocol: "3.0.0", pacer: "0", ops: [], events: ["attention", "task"] } as never });
}

function taskIds(events: { type: string; data: unknown }[], id?: string) {
  return events.filter(event => event.type === "task" && (!id || (event.data as { id?: string }).id === id));
}

describe("one ordinary visibility predicate", () => {
  test("list, replay, the Tasks tree and Dispatch agree on the same fixtures", async () => {
    const ctx = fakeCtx();
    writeStrategy(ctx);
    const ordinary = createTask(ctx, { brief: { goal: "ordinary", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60 });
    const orchestrate = createTask(ctx, { brief: { goal: "engine orchestrator", repo: tmpDir() }, kind: "orchestrate", requestedExecutor: null, timeoutS: 60 });
    const root = createTask(ctx, { brief: { goal: "workflow engine root", repo: tmpDir() }, kind: "workflow-root", requestedExecutor: null, timeoutS: 60 });
    const step = createTask(ctx, { brief: { goal: "marked step", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60, workflowStep: true });
    updateTask(ctx, step.id, t => { t.state = "running"; t.executor = "codex"; });
    upsertLiveness(ctx, {
      node: `task:${step.id}`, reason: "no_progress", since: ctx.now - 30, attempts: 1, nudges: 0,
      nextAt: ctx.now + 30, progressMark: null, stalledAt: ctx.now - 10, escalatedAt: null,
    });
    const link = (id: string) => dispatchDatabase(ctx).query(
      "INSERT INTO work_nodes(task_id, parent_id, root_id, depth, options, dependencies) VALUES (?, NULL, ?, 0, '{}', '[]')",
    ).run(id, id);
    for (const id of [ordinary.id, orchestrate.id, root.id, step.id]) {
      link(id);
      await publish(ctx, [{ type: "task", data: taskData(readTask(ctx, id)!) }]);
    }

    const fixtures = [
      { id: ordinary.id, kind: "research", runStep: false, visibility: "ordinary" as const },
      { id: orchestrate.id, kind: "orchestrate", runStep: false, visibility: "engine-owned" as const },
      { id: root.id, kind: "workflow-root", runStep: false, visibility: "engine-owned" as const },
      { id: step.id, kind: "research", runStep: true, visibility: "run-step" as const },
    ];
    for (const fixture of fixtures) expect(ordinaryVisibility(fixture)).toBe(fixture.visibility);

    const listed = await callOp(ctx, "task.list", { limit: 20 }) as { tasks: { id: string; runStep?: boolean }[] };
    const work = listWork(ctx, { relation: "all", limit: 20, excludeRunSteps: true });
    const replay = eventsSince(ctx, 0, 3).events;
    await buildRustProbe();
    const rustList = await rustRequest(ctx, { op: "task_list", limit: 20 }) as { tasks: { id: string; runStep?: boolean; liveness?: { stalled?: boolean } | null }[] };
    const rustReplay = await rustRequest(ctx, { op: "events", since: 0, protocol: 3 }) as { events: { type: string; data: { id?: string; runStep?: boolean; liveness?: { stalled?: boolean; reason?: string } | null } }[] };

    const snap = await liveSnapshot(ctx);
    let state = hello();
    state = reduceStore(state, { type: "snapshot", snapshot: snap.snapshot as never });
    for (const event of taskIds(replay)) state = reduceStore(state, { type: "event", event: event as never });
    // A native-shaped engine event must not re-enter if replay ever forwarded it.
    state = reduceStore(state, { type: "event", event: { seq: 9, at: ctx.now, type: "task", data: { id: orchestrate.id, kind: "orchestrate", state: "stopped", goal: "engine orchestrator", executor: null, backend: null, worktree: null, updatedAt: ctx.now } } as never });
    const tree = tasksScreenTree(state.snapshot as never, work.tasks, [], { repo: null }, ctx.now).map(node => node.id);
    const kept = new Set(state.snapshot!.tasks.map(task => task.id));

    for (const fixture of fixtures) {
      const ordinarySurface = fixture.visibility === "ordinary";
      expect(listed.tasks.some(task => task.id === fixture.id)).toBe(ordinarySurface);
      expect(rustList.tasks.some(task => task.id === fixture.id)).toBe(ordinarySurface);
      expect(work.tasks.some(task => task.id === fixture.id)).toBe(ordinarySurface);
      expect(tree.includes(fixture.id)).toBe(ordinarySurface);
      expect(taskIds(replay, fixture.id)).toHaveLength(fixture.visibility === "engine-owned" ? 0 : 1);
      expect(taskIds(rustReplay.events, fixture.id)).toHaveLength(fixture.visibility === "engine-owned" ? 0 : 1);
      expect(kept.has(fixture.id)).toBe(fixture.visibility !== "engine-owned");
    }
    const stepEvent = taskIds(replay, step.id)[0]!.data as { runStep?: boolean; liveness?: { stalled?: boolean; reason?: string } };
    const rustStep = taskIds(rustReplay.events, step.id)[0]!.data as { runStep?: boolean; liveness?: { stalled?: boolean; reason?: string } | null };
    expect(stepEvent.runStep).toBe(true);
    expect(stepEvent.liveness).toMatchObject({ stalled: true, reason: "no_progress" });
    expect(rustStep.runStep).toBe(true);
    expect(rustStep.liveness).toMatchObject({ stalled: true, reason: "no_progress" });
    const waves = executionWaves({
      detail: { run: { id: "run" }, steps: [{ stepId: "one", status: "running", attempt: 1, startedAt: 1, taskId: step.id } as RunStepRow] } as RunDetail,
      liveness: new Map(state.snapshot!.tasks.flatMap(task => task.liveness ? [[task.id, task.liveness] as const] : [])),
    });
    expect(waves?.waves[0]?.steps[0]?.liveness).toMatchObject({ stalled: true, reason: "no_progress" });
  });

  test("replay clears stalled liveness and a session pin, and the run board follows", async () => {
    const ctx = fakeCtx();
    writeStrategy(ctx);
    const step = createTask(ctx, { brief: { goal: "stalled step", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60, workflowStep: true });
    updateTask(ctx, step.id, t => { t.state = "running"; t.executor = "codex"; });
    upsertLiveness(ctx, {
      node: `task:${step.id}`, reason: "no_progress", since: 1_791_633_547, attempts: 1, nudges: 0,
      nextAt: ctx.now + 30, progressMark: null, stalledAt: 1_791_633_547, escalatedAt: null,
    });
    const db = taskDatabase(ctx);
    db.run("CREATE TABLE IF NOT EXISTS agent_sessions (id TEXT PRIMARY KEY, task TEXT NOT NULL, request_id TEXT NOT NULL UNIQUE, payload TEXT NOT NULL, record TEXT NOT NULL)");
    db.run("CREATE TABLE IF NOT EXISTS agent_session_revision(id INTEGER PRIMARY KEY CHECK(id=1), generation INTEGER NOT NULL)");
    db.run("INSERT OR IGNORE INTO agent_session_revision VALUES(1,0)");
    for (const action of ["INSERT", "UPDATE", "DELETE"]) {
      db.run(`CREATE TRIGGER IF NOT EXISTS agent_session_revision_${action.toLowerCase()} AFTER ${action} ON agent_sessions BEGIN UPDATE agent_session_revision SET generation=generation+1 WHERE id=1; END`);
    }
    const session = { id: "pin-1", task_id: step.id, ordinal: 0, executor: "codex", request: "pin", cwd: ctx.home, createdAt: ctx.now, attempt: 1, state: "starting" as const, rev: 1, attempts: [] };
    db.query("INSERT INTO agent_sessions(id, task, request_id, payload, record) VALUES (?, ?, ?, ?, ?)").run(session.id, step.id, "req-pin", "{}", JSON.stringify(session));
    await publish(ctx, [{ type: "task", data: taskData(readTask(ctx, step.id)!) }]);
    await buildRustProbe();
    const held = eventsSince(ctx, 0, 3).events.filter(event => event.type === "task").at(-1)!;
    const heldData = held.data as { liveness?: { stalled?: boolean }; activeAgentSessions?: number };
    expect(heldData.liveness?.stalled).toBe(true);
    expect(heldData.activeAgentSessions).toBe(1);
    const rustHeld = await rustRequest(ctx, { op: "events", since: 0, protocol: 3 }) as { events: { type: string; data: { liveness?: { stalled?: boolean } | null; activeAgentSessions?: number } }[] };
    const rustHeldTask = rustHeld.events.filter(event => event.type === "task").at(-1)!;
    expect(rustHeldTask.data.liveness?.stalled).toBe(true);
    expect(rustHeldTask.data.activeAgentSessions).toBe(1);

    clearLiveness(ctx, `task:${step.id}`);
    db.query("DELETE FROM agent_sessions WHERE id=?").run(session.id);
    await publish(ctx, [{ type: "task", data: taskData(readTask(ctx, step.id)!) }]);
    const cleared = eventsSince(ctx, 0, 3).events.filter(event => event.type === "task").at(-1)!;
    const clearedData = cleared.data as { liveness?: unknown; activeAgentSessions?: number; runStep?: boolean };
    expect(clearedData.runStep).toBe(true);
    expect(clearedData.liveness).toBeUndefined();
    expect(clearedData.activeAgentSessions).toBeUndefined();
    const rustCleared = await rustRequest(ctx, { op: "events", since: 0, protocol: 3 }) as { events: { type: string; data: { liveness?: unknown; activeAgentSessions?: number } }[] };
    const rustClearedTask = rustCleared.events.filter(event => event.type === "task").at(-1)!.data;
    expect(rustClearedTask.liveness).toBeUndefined();
    expect(rustClearedTask.activeAgentSessions).toBeUndefined();

    let state = hello();
    state = reduceStore(state, { type: "snapshot", snapshot: { tasks: [{ id: step.id, state: "running", runStep: true, goal: "stalled step", executor: "codex", backend: null, worktree: null, updatedAt: 1, liveness: { stalled: true, reason: "no_progress", since: 1_791_633_547 }, activeAgentSessions: 1 }], seq: 1, at: 1 } as never });
    state = reduceStore(state, { type: "event", event: held as never });
    expect(state.snapshot!.tasks.find(task => task.id === step.id)?.liveness?.stalled).toBe(true);
    state = reduceStore(state, { type: "event", event: cleared as never });
    const row = state.snapshot!.tasks.find(task => task.id === step.id);
    expect(row?.liveness).toBeUndefined();
    expect(row?.activeAgentSessions).toBeUndefined();
    const waves = executionWaves({
      detail: { run: { id: "run" }, steps: [{ stepId: "one", status: "running", attempt: 1, startedAt: 1, taskId: step.id } as RunStepRow] } as RunDetail,
      liveness: new Map(state.snapshot!.tasks.flatMap(task => task.liveness ? [[task.id, task.liveness] as const] : [])),
    });
    expect(waves?.waves[0]?.steps[0]?.liveness).toBeUndefined();
  });

  test("the client window matches a fresh snapshot for both pin orders and a settlement", async () => {
    const replay = async (ctx: Ctx, before: Awaited<ReturnType<typeof liveSnapshot>>, id: string) => {
      await publish(ctx, [{ type: "task", data: taskData(readTask(ctx, id)!) }]);
      const event = eventsSince(ctx, before.seq, 3).events.filter(item => item.type === "task" && (item.data as { id?: string }).id === id).at(-1)!;
      let state = hello();
      state = reduceStore(state, { type: "snapshot", snapshot: before.snapshot as never });
      state = reduceStore(state, { type: "event", event: event as never });
      const fresh = await liveSnapshot(ctx);
      const client = state.snapshot!.tasks.map(task => task.id).sort();
      const service = fresh.snapshot.tasks.map(task => task.id).sort();
      expect(client).toEqual(service);
      return service;
    };

    const inside = fakeCtx();
    writeStrategy(inside);
    const oldest: string[] = [];
    for (let i = 0; i < 199; i++) {
      inside.now += 1;
      oldest.push(createTask(inside, { brief: { goal: `queued ${i}`, repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60 }).id);
    }
    inside.now += 1;
    const running = createTask(inside, { brief: { goal: "running ordinary", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60 });
    updateTask(inside, running.id, t => { t.state = "running"; });
    const insideBefore = await liveSnapshot(inside);
    inside.now += 1;
    const added = createTask(inside, { brief: { goal: "newer queued", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60 });
    const insideIds = await replay(inside, insideBefore, added.id);
    expect(insideIds).toContain(running.id);
    expect(insideIds).toContain(added.id);
    expect(insideIds).not.toContain(oldest[0]);
    expect(insideIds).toHaveLength(200);

    const outside = fakeCtx();
    writeStrategy(outside);
    const pin = createTask(outside, { brief: { goal: "older running", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60 });
    updateTask(outside, pin.id, t => { t.state = "running"; });
    const queued: string[] = [];
    for (let i = 0; i < 200; i++) {
      outside.now += 1;
      queued.push(createTask(outside, { brief: { goal: `later ${i}`, repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60 }).id);
    }
    const outsideBefore = await liveSnapshot(outside);
    outside.now += 1;
    const extra = createTask(outside, { brief: { goal: "newest queued", repo: tmpDir() }, kind: "research", requestedExecutor: null, timeoutS: 60 });
    const outsideIds = await replay(outside, outsideBefore, extra.id);
    expect(outsideIds).toContain(pin.id);
    expect(outsideIds).toContain(extra.id);
    expect(outsideIds).not.toContain(queued[0]);
    expect(outsideIds).toHaveLength(201);

    const stillPinned = await liveSnapshot(outside);
    updateTask(outside, pin.id, t => { t.state = "done"; });
    const settled = await replay(outside, stillPinned, pin.id);
    expect(settled).not.toContain(pin.id);
    expect(settled).toHaveLength(200);
  });

  test("Dispatch panels use the ordinary predicate for the inspector fallback and repository counts", () => {
    const tasks = [
      { id: "ordinary", state: "running", updatedAt: 100, kind: null, repo: { key: "acme/api" } },
      { id: "hidden-step", state: "running", updatedAt: 200, runStep: true as const, repo: { key: "acme/api" } },
      { id: "engine", state: "queued", updatedAt: 300, kind: "orchestrate", repo: { key: "acme/api" } },
    ];
    const ordinary = ordinaryPanelTasks(tasks);
    expect(ordinary.map(task => task.id)).toEqual(["ordinary"]);
    expect(ordinaryVisibility(tasks[0]!)).toBe("ordinary");
    expect(ordinaryVisibility(tasks[1]!)).toBe("run-step");
    expect(ordinaryVisibility(tasks[2]!)).toBe("engine-owned");
    const recent = ordinary.filter(task => task.state === "running").sort((a, b) => b.updatedAt - a.updatedAt)[0];
    expect(recent?.id).toBe("ordinary");
    expect(ordinary.filter(task => task.repo.key === "acme/api")).toHaveLength(1);
  });
});

const front = process.env.PACER_TEST_NATIVE_FRONT_DOOR;
const core = JSON.stringify([process.execPath, join(import.meta.dir, "../src/cli.ts")]);

async function nativeCall(home: string, method: string, params: unknown) {
  const child = Bun.spawn([front!, "api", "--stdio"], {
    env: {
      ...childEnv(home), PATH: process.env.PATH ?? "/usr/bin:/bin",
      PACER_CORE_ARGV: core, PACER_NO_UPDATE_CHECK: "1", PACER_NO_SELF_REPAIR: "1", PACER_DISCOVERY: "off", PACER_DEBUG_NATIVE: "1",
    },
    stdin: "pipe", stdout: "pipe", stderr: "pipe",
  });
  try {
    const request = JSON.stringify({ jsonrpc: "2.0", id: 2, method, params });
    await child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "hello", params: { protocol: 3 } }) + "\n" + request + "\n");
    await child.stdin.end();
    const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    expect(code, stderr).toBe(0);
    expect(stderr.split("\n").some(line => line === `native ${method} 2`), stderr).toBe(true);
    const reply = stdout.trim().split("\n").map(line => JSON.parse(line))[1];
    expect(reply?.error, JSON.stringify(reply?.error)).toBeUndefined();
    return reply.result;
  } finally { if (child.exitCode === null) { child.kill("SIGTERM"); await child.exited; } }
}

test.skipIf(!front)("native dispatch pages ordinary work and Rust replay reads the stop and review outbox", async () => {
  const ctx = fakeCtx();
  writeStrategy(ctx);
  const link = (id: string, parent: string | null, rootId: string, depth: number) => dispatchDatabase(ctx).query(
    "INSERT INTO work_nodes(task_id, parent_id, root_id, depth, options, dependencies) VALUES (?, ?, ?, ?, '{}', '[]')",
  ).run(id, parent, rootId, depth);
  const ordinary = createTask(ctx, { brief: { goal: "ordinary root", repo: ctx.home }, kind: "research", requestedExecutor: null, timeoutS: 60 });
  const child = createTask(ctx, { brief: { goal: "ordinary child", repo: ctx.home }, kind: "research", requestedExecutor: null, timeoutS: 60 });
  link(ordinary.id, null, ordinary.id, 0);
  link(child.id, ordinary.id, ordinary.id, 1);
  const engine = createTask(ctx, { brief: { goal: "hidden engine", repo: ctx.home }, kind: "orchestrate", requestedExecutor: null, timeoutS: 60 });
  link(engine.id, null, engine.id, 0);
  const hidden: string[] = [];
  for (let i = 0; i < 5; i++) {
    ctx.now += 1;
    const step = createTask(ctx, { brief: { goal: `hidden step ${i}`, repo: ctx.home }, kind: "research", requestedExecutor: null, timeoutS: 60, workflowStep: true });
    link(step.id, engine.id, engine.id, 1);
    hidden.push(step.id);
  }
  ctx.now += 1;
  const newest = createTask(ctx, { brief: { goal: "newest ordinary", repo: ctx.home }, kind: "research", requestedExecutor: null, timeoutS: 60 });
  link(newest.id, null, newest.id, 0);
  ctx.now += 1;
  const stalled = createTask(ctx, { brief: { goal: "stopped step", repo: ctx.home }, kind: "research", requestedExecutor: null, timeoutS: 60, workflowStep: true });
  upsertLiveness(ctx, {
    node: `task:${stalled.id}`, reason: "no_progress", since: ctx.now - 5, attempts: 1, nudges: 0,
    nextAt: ctx.now + 30, progressMark: null, stalledAt: ctx.now - 5, escalatedAt: null,
  });
  ctx.now += 1;
  const looseEngine = createTask(ctx, { brief: { goal: "stopped engine", repo: ctx.home }, kind: "orchestrate", requestedExecutor: null, timeoutS: 60 });
  ctx.now += 1;
  const settled = createTask(ctx, { brief: { goal: "reviewed step", repo: ctx.home }, kind: "research", requestedExecutor: null, timeoutS: 60, workflowStep: true });
  updateTask(ctx, settled.id, t => { t.state = "done"; });

  const seen: string[] = [];
  let before: string | undefined;
  for (let page = 0; page < 6; page++) {
    const result = await nativeCall(ctx.home, "dispatch.list", { relation: "all", limit: 1, exclude_run_steps: true, ...(before ? { before } : {}) }) as { tasks: { id: string; runStep?: boolean; engineOwned?: boolean }[]; next: string | null };
    expect(result.tasks).toHaveLength(1);
    expect(result.tasks[0]?.runStep).toBeUndefined();
    expect(result.tasks[0]?.engineOwned).toBeUndefined();
    seen.push(result.tasks[0]!.id);
    if (!result.next) break;
    before = result.next;
  }
  expect(seen.sort()).toEqual([ordinary.id, child.id, newest.id].sort());
  expect(seen.some(id => hidden.includes(id) || id === engine.id)).toBe(false);

  const stopped = await nativeCall(ctx.home, "task.stop", { id: stalled.id, expect_rev: readTask(ctx, stalled.id)!.rev }) as { state?: string };
  expect(stopped.state).toBe("stopped");
  const engineStopped = await nativeCall(ctx.home, "task.stop", { id: looseEngine.id, expect_rev: readTask(ctx, looseEngine.id)!.rev }) as { state?: string };
  expect(engineStopped.state).toBe("stopped");
  const reviewed = await nativeCall(ctx.home, "task.review", { id: settled.id, expect_rev: readTask(ctx, settled.id)!.rev, verdict: "reject" }) as { task?: { review?: { accepted?: boolean } } };
  expect(reviewed.task?.review?.accepted).toBe(false);

  await buildRustProbe();
  const replay = await rustRequest(ctx, { op: "events", since: 0, protocol: 3 }) as { events: { type: string; data: { id?: string; runStep?: boolean; state?: string; liveness?: { stalled?: boolean; reason?: string } | null; review?: { accepted?: boolean } } }[] };
  const tasks = replay.events.filter(event => event.type === "task");
  expect(tasks.some(event => event.data.id === looseEngine.id)).toBe(false);
  const stopEvent = tasks.find(event => event.data.id === stalled.id);
  expect(stopEvent?.data.runStep).toBe(true);
  expect(stopEvent?.data.state).toBe("stopped");
  expect(stopEvent?.data.liveness).toMatchObject({ stalled: true, reason: "no_progress" });
  const reviewEvent = tasks.find(event => event.data.id === settled.id);
  expect(reviewEvent?.data.runStep).toBe(true);
  expect(reviewEvent?.data.review?.accepted).toBe(false);
});
