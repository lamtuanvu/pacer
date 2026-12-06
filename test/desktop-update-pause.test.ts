import { afterEach, expect, test } from "bun:test";
import { Database } from "bun:sqlite";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { makeCtx } from "../src/ctx";
import { beginWorkSync, bindOrcaWorkSync, claimWorkSync, reserveIdle } from "../src/update/desktop/admission";
import { ignorableBlocker, pauseForUpdate, readPaused, resumePaused, waitLevel, PAUSE_AFTER_MS, FORCE_AFTER_MS, type PauseDeps } from "../src/update/desktop/pause";

const roots: string[] = [];
afterEach(() => { for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true }); });
function context() {
  const root = mkdtempSync(join(tmpdir(), "pacer-update-pause-")); roots.push(root);
  return makeCtx({ home: root, pacerHome: join(root, "state"), env: {} });
}
const leases = (ctx: ReturnType<typeof context>) => {
  const db = new Database(join(ctx.pacerHome, "desktop-updates/admission.sqlite"), { readonly: true });
  try { return JSON.parse(db.query<{ state: string }, []>("SELECT state FROM admission WHERE id = 1").get()!.state); }
  finally { db.close(); }
};
function fakeDeps(states: Map<string, string>, log: string[] = []): PauseDeps & { stopped: string[]; resumed: string[] } {
  const stopped: string[] = [], resumed: string[] = [];
  return { stopped, resumed, state: (_c, id) => states.get(id) ?? null,
    stop: (_c, id) => { if (id.endsWith("fail")) throw new Error("refused"); stopped.push(id); states.set(id, "stopped"); },
    resume: async (_c, id) => { resumed.push(id); states.set(id, "queued"); }, log: m => { log.push(m); } };
}

test("wait levels escalate from waiting to pausing to never blocking", () => {
  expect(waitLevel(0)).toBe(0);
  expect(waitLevel(PAUSE_AFTER_MS - 1)).toBe(0);
  expect(waitLevel(PAUSE_AFTER_MS)).toBe(1);
  expect(waitLevel(FORCE_AFTER_MS)).toBe(2);
});

test("pausing stops only active tasks, remembers them, and resume retries each stopped one once", async () => {
  const ctx = context(), log: string[] = [];
  const states = new Map([["t-1-a", "running"], ["t-2-b", "needs_input"], ["t-3-c", "done"], ["t-4-fail", "running"]]);
  const deps = fakeDeps(states, log);
  const blockers = [
    { kind: "task" as const, id: "t-1-a", label: "a" }, { kind: "session" as const, id: "t-2-b/1", label: "b" },
    { kind: "session" as const, id: "t-3-c/2", label: "c" }, { kind: "task" as const, id: "t-4-fail", label: "d" },
    { kind: "operation" as const, id: "queue-drain", label: "Queue drain" },
  ];
  expect(await pauseForUpdate(ctx, blockers, deps)).toEqual(["t-1-a", "t-2-b"]);
  expect(readPaused(ctx)).toEqual(["t-1-a", "t-2-b"]);
  expect(log.some(line => line.includes("could not pause t-4-fail"))).toBe(true);
  // Paused again on a later tick: nothing is stopped twice.
  expect(await pauseForUpdate(ctx, blockers, deps)).toEqual([]);
  // A paused task the user restarted meanwhile is left alone.
  states.set("t-2-b", "running");
  expect(await resumePaused(ctx, deps)).toEqual(["t-1-a"]);
  expect(readPaused(ctx)).toEqual([]);
  expect(await resumePaused(ctx, deps)).toEqual([]);
});

test("level 1 ignores paused work and runs of settled tasks; level 2 ignores everything", async () => {
  const ctx = context();
  const deps = fakeDeps(new Map([["t-1-a", "running"], ["t-2-b", "failed"], ["t-3-c", "running"]]));
  await pauseForUpdate(ctx, [{ kind: "task", id: "t-1-a", label: "a" }], deps);
  const paused = { kind: "task" as const, id: "t-1-a", label: "a" };
  const settledRun = { kind: "session" as const, id: "t-2-b/1", label: "b" };
  const liveRun = { kind: "session" as const, id: "t-3-c/1", label: "c" };
  const operation = { kind: "operation" as const, id: "op", label: "op" };
  expect([paused, settledRun, liveRun, operation].map(b => ignorableBlocker(ctx, b, 0, deps))).toEqual([false, false, false, false]);
  expect([paused, settledRun, liveRun, operation].map(b => ignorableBlocker(ctx, b, 1, deps))).toEqual([true, true, false, false]);
  expect([paused, settledRun, liveRun, operation].map(b => ignorableBlocker(ctx, b, 2, deps))).toEqual([true, true, true, true]);
});

test("a forced reservation drops ignorable and Orca leases only when it then succeeds", async () => {
  const ctx = context();
  const paused = beginWorkSync(ctx, { kind: "task", id: "t-1-a", label: "Paused task" }); claimWorkSync(ctx, paused);
  const orca = beginWorkSync(ctx, { kind: "session", id: "w", label: "Orca worker" }); bindOrcaWorkSync(ctx, orca, { dispatchId: "d", terminal: "term" });
  const busy = beginWorkSync(ctx, { kind: "operation", id: "op", label: "Busy" }); claimWorkSync(ctx, busy);
  const ignorable = (b: { id: string }) => b.id === "t-1-a";
  // Without force everything blocks.
  expect((await reserveIdle(ctx, "tx-1")).blockers.map(b => b.label).sort()).toEqual(["Busy", "Orca worker", "Paused task"]);
  // Level 1: the busy operation still blocks, so nothing is dropped.
  const level1 = await reserveIdle(ctx, "tx-1", { force: { level: 1, ignorable } });
  expect(level1).toEqual({ reserved: false, blockers: [{ kind: "operation", id: "op", label: "Busy" }] });
  expect(leases(ctx).leases).toHaveLength(3);
  // Level 2: nothing blocks; the reservation stands alone, as the native helper requires.
  expect(await reserveIdle(ctx, "tx-1", { force: { level: 2, ignorable } })).toEqual({ reserved: true, blockers: [] });
  expect(leases(ctx)).toMatchObject({ reservation: "tx-1", leases: [] });
});

test("a forced reservation ignores stored runs it is told to", async () => {
  const ctx = context();
  const dir = join(ctx.pacerHome, "runs", "t-20261206-000000-dddd", "1");
  mkdirSync(dir, { recursive: true }); writeFileSync(join(dir, "pid"), String(process.pid));
  expect((await reserveIdle(ctx, "tx-2")).reserved).toBe(false);
  expect(await reserveIdle(ctx, "tx-2", { force: { level: 1, ignorable: b => b.id === "t-20261206-000000-dddd/1" } })).toEqual({ reserved: true, blockers: [] });
});
