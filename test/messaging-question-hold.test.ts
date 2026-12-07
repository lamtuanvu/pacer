import { expect, spyOn, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, tmpDir } from "./helpers";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { validateStrategy } from "../src/config/strategy";
import { defaultHooks } from "../src/classify/hooks";
import { runTask } from "../src/tasks/runner";
import * as policy from "../src/plugins/policy";
import { issueWorkGrant, registerWork } from "../src/dispatch/work";
import { answer, retry, review } from "../src/core/tasks";
import { brokerTick } from "../src/messaging/broker";
import * as callerReach from "../src/messaging/caller-reach";
import { getLiveness } from "../src/messaging/liveness-store";
import { sendMessage } from "../src/messaging/send";
import { beginTurn, claimTurnMessages, deliver, onRunEnded, report } from "../src/messaging/turns";
import * as store from "../src/messaging/store";
import type { Ctx } from "../src/types";

const mode = async () => "normal" as const;
const PLANNER = "external:claude-code:s1";

function home(): Ctx {
  const ctx = fakeCtx({ now: 1_000_000 });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "execution: {launch_mode: headless}\nplanner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  return ctx;
}

function runner() {
  const spawned: string[] = [];
  return { spawned, spawnRunner: (_c: unknown, id: string) => { spawned.push(id); return 1; } };
}

function put(ctx: Ctx, id: string, from: string, body: string, kind: "message" | "question" = "message") {
  return store.insertMessage(ctx, { taskId: id, rootId: `task:${id}`, from, to: `task:${id}`, kind, body, replyTo: null, requestId: `${from}:${id}:${body}` }).message;
}

/** A task whose run is still going; `ask` makes it end with a question to its parent. */
function running(ctx: Ctx, o: { origin?: string; parentWork?: string; repo?: string } = {}) {
  const origin = o.origin ?? "human";
  const t = createTask(ctx, { brief: { goal: "g", repo: o.repo ?? tmpDir() }, kind: "feature", requestedExecutor: null, timeoutS: 600 });
  if (o.parentWork) registerWork(ctx, t.id, {}, o.parentWork);
  updateTask(ctx, t.id, x => {
    if (!o.parentWork) x.origin = origin;
    x.state = "running";
    x.run = { dir: tmpDir(), attempt: 1, executor: "codex", startedAt: ctx.now, mode: "new", workdir: tmpDir(), logFile: "/dev/null", agentSession: { id: "sid-1", source: "header" } };
    x.attempts = [{ executor: "codex", model: null, startedAt: ctx.now - 5, endedAt: ctx.now - 1, exitCode: 0, timedOut: false, limitHit: false, log: "" }];
  });
  return t.id;
}

function ask(ctx: Ctx, id: string, to: string): void {
  ctx.now += 1; // Later than what was sent while it ran.
  updateTask(ctx, id, x => {
    x.state = "needs_input"; x.settledAt = ctx.now; x.question = { text: "Which blue?", at: ctx.now };
    x.result = { status: "needs_input", executor: "codex", model: null, files: "", report: "asked", backend: "direct" };
  });
  store.insertMessage(ctx, { taskId: id, rootId: `task:${id}`, from: `task:${id}`, to, kind: "question", body: "Which blue?", replyTo: null, requestId: `ask:${id}:${ctx.now}` });
}

function settle(ctx: Ctx, id: string): void {
  updateTask(ctx, id, x => {
    x.state = "done"; x.settledAt = ctx.now;
    x.attempts.push({ ...x.attempts[0]!, startedAt: ctx.now, endedAt: ctx.now });
    x.result = { status: "done", executor: "codex", model: null, files: "", report: "done", backend: "direct" };
  });
}

const bodies = (ctx: Ctx, id: string) => store.pendingFor(ctx, `task:${id}`).map(m => m.body);

test("a message waiting when the run ends with a question does not restart the task; the answer's turn carries it", async () => {
  for (const from of ["human", PLANNER, "broker"]) {
    const ctx = home(), { spawned, spawnRunner } = runner();
    const id = running(ctx);
    put(ctx, id, from, "also handle X");
    ask(ctx, id, "human");
    await onRunEnded(ctx, id, spawnRunner);
    await onRunEnded(ctx, id, spawnRunner);
    expect([from, spawned, readTask(ctx, id)!.state, readTask(ctx, id)!.question?.text, bodies(ctx, id)]).toEqual([from, [], "needs_input", "Which blue?", ["also handle X"]]);

    await answer(ctx, id, "Navy", {}, { spawnRunner });
    expect(spawned).toEqual([id]);
    expect(claimTurnMessages(ctx, readTask(ctx, id)!)!.messages.map(m => m.body).sort()).toEqual(["Navy", "also handle X"]);
    ctx.now += 10;
    settle(ctx, id);
    await onRunEnded(ctx, id, spawnRunner);
    await brokerTick(ctx, { mode, spawnRunner });
    expect(spawned).toEqual([id]);
  }
});

test("another task's run-end report and the broker's retries do not restart a task that asked", async () => {
  const ctx = home(), { spawned, spawnRunner } = runner();
  const id = running(ctx);
  ask(ctx, id, "human");
  const child = running(ctx, { origin: `task:${id}` });
  settle(ctx, child);
  await onRunEnded(ctx, child, spawnRunner);
  await report(ctx, child, `task:${id}`, "[held]", "why", "held:x", spawnRunner);
  for (let i = 0; i < 30; i++) { ctx.now += 60; await brokerTick(ctx, { mode, spawnRunner }); }
  expect(spawned).toEqual([]);
  expect(readTask(ctx, id)).toMatchObject({ state: "needs_input", question: { text: "Which blue?" } });
  expect(bodies(ctx, id).sort()).toEqual(["[done] done", "[held] why"]);
});

test("a message waiting on a run whose question was answered live starts its turn at run end", async () => {
  const ctx = home(), { spawned, spawnRunner } = runner();
  const id = running(ctx);
  put(ctx, id, "human", "also handle X");
  ask(ctx, id, "human");
  updateTask(ctx, id, x => { x.state = "done"; x.question!.answer = "Navy"; });
  await onRunEnded(ctx, id, spawnRunner);
  expect(spawned).toEqual([id]);
});

test("a person's direct send to a task that asked still starts a turn", async () => {
  const ctx = home(), { spawned, spawnRunner } = runner();
  const id = running(ctx);
  ask(ctx, id, "human");
  await onRunEnded(ctx, id, spawnRunner);
  expect((await sendMessage(ctx, { to: `task:${id}`, body: "never mind" }, { participant: "human", spawnRunner })).delivery).toBe("turn_started");
  expect(spawned).toEqual([id]);
});

const delegateTo = (ids: string[]) => async (c: Ctx, input: { brief: { goal: string; repo: string }; reuseWorktree?: string; commitWith?: (f: () => any) => any }) => {
  const create = () => {
    const t = createTask(c, { brief: input.brief, kind: "feature", requestedExecutor: "codex", timeoutS: 600 });
    ids.push(t.id);
    return updateTask(c, t.id, x => { x.origin = "human"; x.worktree = input.reuseWorktree; });
  };
  return input.commitWith!(create);
};

test("retrying a task that asked moves its waiting messages to the retry and never starts the old task beside it", async () => {
  const ctx = home(), { spawned, spawnRunner } = runner(), ids: string[] = [];
  const id = running(ctx);
  put(ctx, id, "human", "also handle X");
  store.insertMessage(ctx, { taskId: id, rootId: `task:${id}`, from: "broker", to: `task:${id}`, kind: "nudge", body: "pacer: your run was idle", replyTo: null, requestId: "nudge" });
  ask(ctx, id, "human");
  await onRunEnded(ctx, id, spawnRunner);
  await retry(ctx, id, {}, { delegate: delegateTo(ids) as never });
  const next = ids[0]!;
  expect(readTask(ctx, id)!.retriedBy).toBe(next);
  expect([bodies(ctx, id), bodies(ctx, next)]).toEqual([[], ["also handle X"]]);
  expect(store.thread(ctx, next).map(m => m.body)).toContain("also handle X");

  updateTask(ctx, next, x => { x.state = "running"; });
  for (let i = 0; i < 10; i++) { ctx.now += 75; await brokerTick(ctx, { mode, spawnRunner }); }
  await onRunEnded(ctx, id, spawnRunner);
  expect(spawned).toEqual([]);

  // The retry's own run end delivers what moved.
  updateTask(ctx, next, x => { x.run = readTask(ctx, id)!.run; x.attempts = [...readTask(ctx, id)!.attempts]; });
  settle(ctx, next);
  await onRunEnded(ctx, next, spawnRunner);
  expect(spawned).toEqual([next]);
});

test("a report that reaches a retried task goes to the retry", async () => {
  const ctx = home(), { spawned, spawnRunner } = runner();
  const id = running(ctx), next = running(ctx);
  ask(ctx, id, "human");
  updateTask(ctx, id, x => { x.retriedBy = next; });
  const child = running(ctx, { origin: `task:${id}` });
  settle(ctx, child);
  await onRunEnded(ctx, child, spawnRunner);
  expect([spawned, bodies(ctx, id), bodies(ctx, next)]).toEqual([[], [], ["[done] done"]]);
});

test("waiting messages of a retried task follow its retry's retry, and stay put when that one is closed", async () => {
  const ctx = home(), { spawned, spawnRunner } = runner();
  const id = running(ctx), second = running(ctx), third = running(ctx);
  ask(ctx, id, "human");
  updateTask(ctx, id, x => { x.retriedBy = second; });
  updateTask(ctx, second, x => { x.state = "failed"; x.retriedBy = third; });
  updateTask(ctx, third, x => { x.dismissed = true; });
  put(ctx, id, "human", "also handle X");
  await brokerTick(ctx, { mode, spawnRunner });
  expect([spawned, bodies(ctx, id), bodies(ctx, third)]).toEqual([[], ["also handle X"], []]);
  updateTask(ctx, third, x => { delete x.dismissed; });
  ctx.now += 600;
  await brokerTick(ctx, { mode, spawnRunner });
  expect([spawned, bodies(ctx, id), bodies(ctx, second), bodies(ctx, third)]).toEqual([[], [], [], ["also handle X"]]);
});

test("a parent task's plain message to its asking child starts a turn", async () => {
  const ctx = home(), { spawned, spawnRunner } = runner();
  const parent = running(ctx);
  const child = running(ctx, { origin: `task:${parent}` });
  ask(ctx, child, `task:${parent}`);
  const scoped = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: parent } };
  expect((await sendMessage(scoped, { to: `task:${child}`, body: "navy" }, { spawnRunner })).delivery).toBe("turn_started");
  expect(spawned).toEqual([child]);
});

test("a managed-work parent's plain message to its asking child starts a turn; a waiting one does not", async () => {
  const ctx = home(), { spawned, spawnRunner } = runner();
  const root = running(ctx);
  registerWork(ctx, root, { allowDelegation: true });
  const child = running(ctx, { parentWork: root, repo: readTask(ctx, root)!.brief.repo });
  put(ctx, child, `task:${root}`, "early");
  ask(ctx, child, `task:${root}`);
  await onRunEnded(ctx, child, spawnRunner);
  expect([spawned, readTask(ctx, child)!.state]).toEqual([[], "needs_input"]);
  const scoped = { ...ctx, env: { PACER_WORK_GRANT: issueWorkGrant(ctx, root, 2), PACER_ROLE: "executor" } };
  expect((await sendMessage(scoped, { to: `task:${child}`, body: "navy" }, { spawnRunner })).delivery).toBe("turn_started");
  expect(spawned).toEqual([child]);
  // The turn drops the question, as any task's does, so it holds nothing sent during the turn.
  expect(readTask(ctx, child)!.question).toBeUndefined();
});

test("a settled parent task is started to read its child's question, not locked in a cycle with the child", async () => {
  for (const delivered of [false, true]) {
    const ctx = home(), { spawned, spawnRunner } = runner();
    const parent = running(ctx);
    settle(ctx, parent);
    const child = running(ctx, { origin: `task:${parent}` });
    put(ctx, child, `task:${parent}`, "also handle X");
    if (delivered) store.claimPending(ctx, `task:${child}`, "turn");
    ask(ctx, child, `task:${parent}`);
    await onRunEnded(ctx, child, spawnRunner);
    for (let i = 0; i < 3; i++) { ctx.now += 75; await brokerTick(ctx, { mode, spawnRunner }); }
    expect([delivered, spawned, readTask(ctx, child)!.question?.text]).toEqual([delivered, [parent], "Which blue?"]);
  }
});

test("a planner that messaged the task while it ran is still woken to answer its question", async () => {
  const ctx = home(), { spawned, spawnRunner } = runner();
  const id = running(ctx, { origin: PLANNER });
  updateTask(ctx, id, x => { x.callerReach = { participant: PLANNER, session: "s1", cwd: tmpDir(), terminal: { kind: "orca", handle: "term_x" }, at: ctx.now } as callerReach.CallerReach; });
  put(ctx, id, PLANNER, "also handle X");
  ask(ctx, id, PLANNER);
  await onRunEnded(ctx, id, spawnRunner);
  const alive = spyOn(callerReach, "callerAlive").mockResolvedValue("alive");
  const wakes: string[] = [];
  const callerWake = async (_c: unknown, _r: unknown, text: string) => { wakes.push(text); return "sent" as const; };
  try {
    for (const at of [0, 300, 600, 1200, 2400]) await brokerTick({ ...ctx, now: ctx.now + at }, { mode, spawnRunner, callerWake });
  } finally { alive.mockRestore(); }
  expect([spawned, wakes.length]).toEqual([[], 3]);
  expect(wakes[0]).toContain(`task ${id} asked a question`);
  expect(getLiveness(ctx, `task:${id}`)).toBeNull();
});

test("a direct message that could not start its turn at once is retried by the broker", async () => {
  const ctx = home(), { spawned, spawnRunner } = runner();
  const id = running(ctx, { origin: PLANNER });
  ask(ctx, id, PLANNER);
  ctx.now += 5;
  put(ctx, id, PLANNER, "use navy");
  for (let i = 0; i < 3; i++) { ctx.now += 60; await brokerTick(ctx, { mode, spawnRunner }); }
  expect(spawned).toEqual([id]);
});

test("a sent-back task is no longer replaced by its settled retry: it gets what was sent while it ran", async () => {
  for (const dismissed of [false, true]) {
    const ctx = home(), { spawned, spawnRunner } = runner(), ids: string[] = [];
    const id = running(ctx);
    settle(ctx, id);
    ctx.now += 10;
    await retry(ctx, id, {}, { delegate: delegateTo(ids) as never });
    updateTask(ctx, ids[0]!, x => { x.state = "failed"; if (dismissed) x.dismissed = true; });
    ctx.now += 10;
    await review(ctx, id, { verdict: "send_back", note: "tighten" }, { spawnRunner });
    expect(spawned).toEqual([id]);
    claimTurnMessages(ctx, readTask(ctx, id)!);
    updateTask(ctx, id, x => { x.state = "running"; });
    put(ctx, id, "human", "also handle X");
    ctx.now += 10;
    settle(ctx, id);
    await onRunEnded(ctx, id, spawnRunner);
    expect([spawned, bodies(ctx, id), bodies(ctx, ids[0]!)]).toEqual([[id, id], ["also handle X"], []]);
  }
});

test("a retried task that ran again still starts nothing on its own beside an active retry", async () => {
  const ctx = home(), { spawned, spawnRunner } = runner();
  const id = running(ctx), next = running(ctx);
  updateTask(ctx, id, x => { x.retriedBy = next; });
  store.recordTurn(ctx, { id: "turn", taskId: id, rootId: `task:${id}`, at: ctx.now + 5 });
  store.endTurn(ctx, "turn", "done", ctx.now + 6);
  ctx.now += 10;
  put(ctx, id, "human", "also handle X");
  // Still running: its messages stay with it.
  expect((await deliver(ctx, `task:${id}`, spawnRunner, { automatic: true })).delivery).toBe("queued");
  expect(bodies(ctx, id)).toEqual(["also handle X"]);
  settle(ctx, id);
  await onRunEnded(ctx, id, spawnRunner);
  await beginTurn(ctx, id, spawnRunner, { automatic: true });
  expect([spawned, bodies(ctx, next)]).toEqual([[], ["also handle X"]]);
});

test("a message a guardrail holds moves to the retry too", async () => {
  const ctx = home(), ids: string[] = [];
  const id = running(ctx);
  store.insertMessage(ctx, { taskId: id, rootId: `task:${id}`, from: "human", to: `task:${id}`, kind: "message", body: "x", replyTo: null, requestId: "h", status: "held" });
  ask(ctx, id, "human");
  await retry(ctx, id, {}, { delegate: delegateTo(ids) as never });
  expect(store.thread(ctx, ids[0]!).map(m => [m.to, m.status])).toEqual([[`task:${ids[0]}`, "held"]]);
});

test("a retry or a question that lands while an automatic turn is admitted stops it", async () => {
  for (const change of ["retry", "ask"]) {
    const ctx = home(), { spawned, spawnRunner } = runner();
    const id = running(ctx), next = running(ctx);
    settle(ctx, id);
    put(ctx, id, "human", "also handle X");
    ctx.now += 10;
    const real = policy.applyPolicy;
    const spy = spyOn(policy, "applyPolicy").mockImplementation(((c: Ctx, decision: string, ...rest: unknown[]) => {
      if (decision === "route") {
        if (change === "ask") ask(ctx, id, "human");
        else updateTask(ctx, id, x => { x.retriedBy = next; });
      }
      return (real as (...a: unknown[]) => unknown)(c, decision, ...rest);
    }) as never);
    try { await brokerTick(ctx, { mode, spawnRunner }); } finally { spy.mockRestore(); }
    expect([change, spawned]).toEqual([change, []]);
  }
});

test("a message sent after the agent exits but before its runner settles the question waits too", async () => {
  // The runner's clock is fixed when it starts, long before the run ends.
  const ctx = home(), { spawned, spawnRunner } = runner();
  ctx.now = Date.now() / 1000 - 600;
  const s = validateStrategy({ execution: { launch_mode: "headless" }, planner: "claude-code", providers: { "claude-code": {}, codex: {} } }, "test");
  const t = createTask(ctx, { brief: { goal: "g", repo: tmpDir() }, kind: "feature", requestedExecutor: "codex", timeoutS: 900 });
  const id = t.id;
  updateTask(ctx, id, x => { x.origin = "human"; });
  await runTask(ctx, id, {
    loadStrategy: () => s, hooks: defaultHooks, spawnRunner,
    verifyRepo: async () => { put({ ...ctx, now: Date.now() / 1000 }, id, "human", "also handle X"); await Bun.sleep(20); return { files: "" }; },
    computeStatus: async (c: Ctx) => ({ generatedAt: c.now, strategy: "test", planner: "claude-code", mode: "normal", disabled: false, calendarPace: false, providers: [{ id: "codex", usage: "unmetered", windows: [], binding: null, verdict: "OK", installed: true, stale: false }], executors: { ranked: [], excluded: [] } }),
    runAttempt: async (c: Ctx, cfg: { id: string }) => {
      const at = Date.now() / 1000;
      updateTask(c, id, x => {
        x.question = { text: "Which blue?", at };
        x.run = { dir: tmpDir(), attempt: 1, executor: cfg.id, startedAt: at, mode: "new", workdir: tmpDir(), logFile: "/dev/null", agentSession: { id: "sid-1", source: "header" } };
      });
      return { exec: { code: 0, stdout: "ok", stderr: "", timedOut: false }, report: "asked", attempt: { executor: cfg.id, model: null, startedAt: ctx.now, endedAt: at, exitCode: 0, timedOut: false, limitHit: false, log: "" } };
    },
  } as never);
  expect([spawned, readTask(ctx, id)!.state, readTask(ctx, id)!.question?.text, bodies(ctx, id)]).toEqual([[], "needs_input", "Which blue?", ["also handle X"]]);
});
