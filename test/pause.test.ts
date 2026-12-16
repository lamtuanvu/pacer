import { expect, test } from "bun:test";
import { pause, resume, readPause } from "../src/core/pause";
import { callOp } from "../src/api/ops";
import { drainQueue } from "../src/tasks/drain";
import { queueDeps } from "./queue-helpers";
import { delegate } from "../src/tasks/api";
import { validateStrategy } from "../src/config/strategy";
import { computeStatus } from "../src/engine/status";
import { renderHook } from "../src/render/hook";
import { sessionStart } from "../src/install/session";
import { fakeCtx } from "./helpers";
const strategy = () => validateStrategy({planner: "claude-code", providers: {"claude-code": {}, codex: {}}}, "test");
test("pause persists, queues delegation before spawning, expires and resumes", async () => {
  const ctx = fakeCtx();
  const state = pause(ctx, {for: "1h", reason: "break", by: "planner"});
  expect(state).toEqual({until: ctx.now + 3600, reason: "break", by: "planner"});
  expect(readPause(ctx)).toEqual(state);
  expect((await delegate(ctx, {brief: {goal: "work", repo: ctx.home}}, () => {throw Error("spawned");}, strategy()))).toMatchObject({state: "queued", queue: {reason: "paused"}});
  const st = await computeStatus(ctx, strategy(), {profile: null});
  expect(st.paused).toEqual(state);
  const line = "Delegation paused until 20:00 — do the work yourself or wait.";
  expect(renderHook(st, "codex")).toContain(line);
  expect(await sessionStart(ctx, "claude-code", {status: async () => st})).toContain(line);
  expect(readPause({...ctx, now: state.until!})).toBeNull();
  expect(resume(ctx)).toEqual({resumed: true});
  expect(readPause(ctx)).toBeNull();
});
test("pause operations reject invalid durations and resume clears state", async () => {
  const ctx = fakeCtx();
  for (const duration of ["8d", "0m", "-1h", "1.5h", "1s"]) await expect(callOp(ctx, "delegation.pause", {for: duration})).rejects.toMatchObject({code: "invalid_input"});
  expect(await callOp(ctx, "delegation.pause", {for: "7d"})).toMatchObject({until: ctx.now + 604800});
  expect(await callOp(ctx, "delegation.resume", {})).toEqual({resumed: true});
  expect(readPause(ctx)).toBeNull();
});

test("paused delegation queues and starts on drain after expiry", async () => {
  const ctx = fakeCtx(), state = pause(ctx, {for: "1h"});
  const task = (await delegate(ctx, {brief: {goal: "work", repo: ctx.home}}, () => {throw Error("spawned while paused");}, strategy()));
  expect(task.queue?.reason).toBe("paused");
  expect(await drainQueue(ctx, () => process.pid, queueDeps())).toEqual([]);
  expect(await drainQueue({...ctx, now: state.until!}, () => process.pid, queueDeps())).toEqual([task.id]);
});
