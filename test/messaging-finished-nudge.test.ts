// A finished task whose report is unread has handed the next move to its planner: the broker must not restart it.
import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, tmpDir } from "./helpers";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { brokerTick } from "../src/messaging/broker";
import { getLiveness } from "../src/messaging/liveness-store";
import { claimTurnMessages, deliver, onRunEnded } from "../src/messaging/turns";
import { inbox, insertMessage, messagesDatabase } from "../src/messaging/store";
import type { MsgKind } from "../src/messaging/types";
import type { Ctx } from "../src/types";

const mode = async () => "normal" as const;
const PLANNER = "external:planner";

function setup() {
  const ctx = fakeCtx({ now: 1_000_000 });
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  return ctx;
}
function settledTask(ctx: Ctx, origin: string) {
  const { id } = createTask(ctx, { brief: { goal: "g", repo: tmpDir() }, kind: "feature", requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, id, t => { t.origin = origin; });
  settle(ctx, id);
  return id;
}
/** The attempt ends "done", as the runner leaves it. */
function settle(ctx: Ctx, id: string) {
  updateTask(ctx, id, t => {
    t.state = t.question ? "needs_input" : "done"; t.settledAt = ctx.now;
    t.attempts.push({ executor: "codex", model: null, startedAt: ctx.now, endedAt: ctx.now, exitCode: 0, timedOut: false, limitHit: false, log: "" });
    t.run = { dir: tmpDir(), attempt: t.attempts.length, executor: "codex", startedAt: ctx.now, mode: "new", workdir: tmpDir(), logFile: "/dev/null", agentSession: { id: "sid-1", source: "header" } };
    t.result = { status: "done", executor: "codex", model: null, files: "", report: "done", backend: "direct" };
  });
}
const send = (ctx: Ctx, from: string, to: string, kind: MsgKind, body = "x") =>
  insertMessage(ctx, { taskId: to.startsWith("task:") ? to.slice(5) : from.slice(5), rootId: to, from, to, kind, body, replyTo: null, requestId: null }).message;

/** Runs every turn the broker starts to its end, a minute per tick. */
function driver(ctx: Ctx) {
  const spawned: string[] = [];
  const spawn = (_c: Ctx, id: string) => { spawned.push(id); return 1; };
  let now = ctx.now, ran = 0;
  const drain = async () => {
    while (ran < spawned.length) {
      const id = spawned[ran++]!, at = { ...ctx, now };
      claimTurnMessages(at, readTask(at, id)!);
      d.during?.(at, id);
      settle(at, id);
      await onRunEnded(at, id, spawn);
    }
  };
  const d = {
    spawned, drain, spawn, during: undefined as ((at: Ctx, id: string) => void) | undefined,
    ticks: async (n: number) => { for (let i = 0; i < n; i++) { now += 60; await brokerTick({ ...ctx, now }, { mode, spawnRunner: spawn }); await drain(); } },
    at: () => ({ ...ctx, now }),
  };
  return d;
}

for (const kind of ["message", "question"] as const) {
  test(`a finished task that replied to its planner's ${kind} is not restarted while its report is unread`, async () => {
    const ctx = setup(), d = driver(ctx);
    const id = settledTask(ctx, PLANNER);
    send(ctx, PLANNER, `task:${id}`, kind);
    await deliver(ctx, `task:${id}`, d.spawn);
    await d.drain();
    expect(d.spawned).toEqual([id]);
    expect(inbox(ctx, PLANNER, { unreadOnly: true }).map(m => m.kind)).toEqual(["report"]);
    await d.ticks(60);
    expect(d.spawned).toEqual([id]);
    expect(getLiveness(ctx, `task:${id}`)).toBeNull();
    // The planner's own ladder now covers the owed decision.
    expect(getLiveness(ctx, PLANNER)?.reason).toBe("caller_decision");
  });
}

test("a parent task and its child that exchanged messages are not restarted", async () => {
  const ctx = setup(), d = driver(ctx);
  const parent = settledTask(ctx, PLANNER), child = settledTask(ctx, `task:${parent}`);
  send(ctx, `task:${parent}`, `task:${child}`, "message");
  await deliver(ctx, `task:${child}`, d.spawn);
  await d.drain();
  const before = [...d.spawned];
  await d.ticks(30);
  expect(d.spawned).toEqual(before);
});

test("a planner's question the task has not replied to still blocks the planner on it", async () => {
  const ctx = setup(), d = driver(ctx);
  const id = settledTask(ctx, PLANNER);
  send(ctx, `task:${id}`, PLANNER, "report", "earlier");
  const later = { ...ctx, now: ctx.now + 10 };
  send(later, PLANNER, `task:${id}`, "question");
  messagesDatabase(ctx).query("UPDATE messages SET status='delivered', delivered_at=? WHERE kind='question'").run(later.now);
  await d.ticks(1);
  expect(getLiveness(ctx, `task:${id}`)?.reason).toBe("cycle");
});

test("nudge turns that answer nothing use up a real cycle's nudges", async () => {
  const ctx = setup(), d = driver(ctx);
  const a = settledTask(ctx, PLANNER), b = settledTask(ctx, PLANNER);
  for (const [x, y] of [[a, b], [b, a]] as const) send(ctx, `task:${x}`, `task:${y}`, "question");
  messagesDatabase(ctx).query("UPDATE messages SET status='delivered', delivered_at=?").run(ctx.now);
  await d.ticks(60);
  expect(d.spawned.length).toBe(3);
  const node = `task:${d.spawned[0]}`;
  expect(new Set(d.spawned).size).toBe(1);
  expect(getLiveness(ctx, node)).toMatchObject({ reason: "cycle", nudges: 3 });
  expect(getLiveness(ctx, node)?.stalledAt).not.toBeNull();
  // The peer asking again starts a fresh count.
  const peer = node === `task:${a}` ? `task:${b}` : `task:${a}`;
  send(d.at(), peer, node, "question", "again");
  await deliver(d.at(), node, d.spawn);
  await d.drain();
  const delivered = d.spawned.length;
  await d.ticks(3);
  expect(d.spawned.length).toBeGreaterThan(delivered);
});

test("messages a nudged task sends outside the cycle, or repeats into it, do not restart the count", async () => {
  for (const toPlanner of [true, false]) {
    const ctx = setup(), d = driver(ctx);
    const a = settledTask(ctx, PLANNER), b = settledTask(ctx, PLANNER);
    for (const [x, y] of [[a, b], [b, a]] as const) send(ctx, `task:${x}`, `task:${y}`, "question");
    messagesDatabase(ctx).query("UPDATE messages SET status='delivered', delivered_at=?").run(ctx.now);
    d.during = (at, id) => {
      const m = send(at, `task:${id}`, toPlanner ? PLANNER : `task:${id === a ? b : a}`, "question", "still waiting");
      messagesDatabase(at).query("UPDATE messages SET status='delivered', delivered_at=? WHERE id=?").run(at.now, m.id);
    };
    await d.ticks(60);
    expect(d.spawned.length).toBe(3);
  }
});

for (const kind of ["message", "question"] as const) {
  test(`a task that answered its planner's ${kind} with a question of its own keeps that question`, async () => {
    const ctx = setup(), d = driver(ctx);
    const id = settledTask(ctx, PLANNER);
    send(ctx, PLANNER, `task:${id}`, kind);
    await deliver(ctx, `task:${id}`, d.spawn);
    d.during = (at, task) => updateTask(at, task, t => { t.question = { text: "which?", at: at.now }; });
    await d.drain();
    expect(readTask(ctx, id)?.state).toBe("needs_input");
    await d.ticks(30);
    expect(d.spawned).toEqual([id]);
    expect(readTask(ctx, id)?.question?.text).toBe("which?");
    expect(getLiveness(ctx, PLANNER)?.reason).toBe("caller_decision");
  });
}

test("a nudge turn sends no report to the broker", async () => {
  const ctx = setup(), d = driver(ctx);
  const id = settledTask(ctx, PLANNER);
  send(ctx, "broker", `task:${id}`, "nudge");
  await deliver(ctx, `task:${id}`, d.spawn);
  await d.drain();
  expect(d.spawned).toEqual([id]);
  expect(inbox(ctx, "broker")).toEqual([]);
});
