import { afterEach, expect, test } from "bun:test";
import { Database } from "bun:sqlite";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { makeCtx } from "../src/ctx";
import { beginWorkSync, bindOrcaWorkSync, claimWorkSync, reserveIdle } from "../src/update/desktop/admission";
import { ignorableBlocker, pauseForUpdate, readPaused, resumePaused, waitLevel, PAUSE_AFTER_MS, FORCE_AFTER_MS, STOP_SETTLE_S, RESUME_GIVE_UP_S, type PauseDeps } from "../src/update/desktop/pause";

const roots: string[] = [];
afterEach(() => { for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true }); });
function context() {
  const root = mkdtempSync(join(tmpdir(), "pacer-update-pause-")); roots.push(root);
  return makeCtx({ home: root, pacerHome: join(root, "state"), env: {} });
}
const admission = (ctx: ReturnType<typeof context>) => {
  const db = new Database(join(ctx.pacerHome, "desktop-updates/admission.sqlite"), { readonly: true });
  try { return JSON.parse(db.query<{ state: string }, []>("SELECT state FROM admission WHERE id = 1").get()!.state); }
  finally { db.close(); }
};
type Fake = PauseDeps & { stopped: string[]; resumed: string[]; clock: { now: number }; lines: string[] };
function fakeDeps(ctx: ReturnType<typeof context>, states: Map<string, string>, attempts = new Map<string, number>(), stopTo = "stopped"): Fake {
  const stopped: string[] = [], resumed: string[] = [], clock = { now: 1000 }, lines: string[] = [];
  return { stopped, resumed, clock, lines, now: () => clock.now,
    state: (_c, id) => states.get(id) ?? null, currentAttempt: (_c, id) => attempts.get(id) ?? null,
    stop: (_c, id) => {
      // The pause is recorded before any stop, so a stopped task is never lost.
      expect(readPaused(ctx)).toContain(id);
      if (id.endsWith("fail")) throw new Error("refused");
      stopped.push(id); states.set(id, stopTo);
    },
    resume: async (_c, id) => { if (id.endsWith("noresume")) throw new Error("no attempts left"); resumed.push(id); states.set(id, "queued"); },
    log: m => { lines.push(m); } };
}

test("work pauses at once, then stops blocking", () => {
  expect(waitLevel(PAUSE_AFTER_MS - 1)).toBe(0);
  expect(waitLevel(PAUSE_AFTER_MS)).toBe(1);
  expect(waitLevel(FORCE_AFTER_MS)).toBe(2);
});

test("pausing stops only active tasks of current runs, and resume retries each stopped one once", async () => {
  const ctx = context();
  const states = new Map([["t-1-a", "running"], ["t-2-b", "needs_input"], ["t-3-c", "done"], ["t-4-fail", "running"]]);
  const deps = fakeDeps(ctx, states, new Map([["t-2-b", 1], ["t-3-c", 2]]));
  const blockers = [
    { kind: "task" as const, id: "t-1-a", label: "a" }, { kind: "session" as const, id: "t-2-b/1", label: "b" },
    { kind: "session" as const, id: "t-3-c/2", label: "c" }, { kind: "task" as const, id: "t-4-fail", label: "d" },
    { kind: "operation" as const, id: "queue-drain", label: "Queue drain" },
  ];
  expect(await pauseForUpdate(ctx, blockers, deps)).toEqual(["t-1-a", "t-2-b"]);
  expect(readPaused(ctx)).toEqual(["t-1-a", "t-2-b"]);
  expect(deps.lines.some(line => line.includes("could not pause t-4-fail"))).toBe(true);
  expect(await pauseForUpdate(ctx, blockers, deps)).toEqual([]); // nothing is stopped twice
  states.set("t-2-b", "done"); // settled another way meanwhile: dropped, not retried
  expect(await resumePaused(ctx, deps)).toEqual(["t-1-a"]);
  expect(readPaused(ctx)).toEqual([]);
  expect(await resumePaused(ctx, deps)).toEqual([]);
});

test("a stale older attempt never pauses a task whose current attempt survives", async () => {
  const ctx = context();
  const states = new Map([["t-1-a", "running"]]), deps = fakeDeps(ctx, states, new Map([["t-1-a", 2]]));
  const stale = { kind: "session" as const, id: "t-1-a/1", label: "old run" };
  expect(await pauseForUpdate(ctx, [stale], deps)).toEqual([]);
  expect(deps.stopped).toEqual([]);
  expect(ignorableBlocker(ctx, stale, 1, deps)).toBe(true);
  expect(ignorableBlocker(ctx, { kind: "session", id: "t-1-a/2", label: "current run" }, 1, deps)).toBe(false);
});

test("a paused task still settling its stop stays recorded until it is stopped", async () => {
  const ctx = context();
  // A provider task keeps `running` while its stop is pending.
  const states = new Map([["t-1-a", "running"]]), deps = fakeDeps(ctx, states, new Map(), "running");
  await pauseForUpdate(ctx, [{ kind: "task", id: "t-1-a", label: "a" }], deps);
  expect(await resumePaused(ctx, deps)).toEqual([]);
  expect(readPaused(ctx)).toEqual(["t-1-a"]);
  states.set("t-1-a", "stopped");
  expect(await resumePaused(ctx, deps)).toEqual(["t-1-a"]);
  expect(readPaused(ctx)).toEqual([]);
});

test("a failing resume is kept and retried, and given up after an hour", async () => {
  const ctx = context(), states = new Map([["t-2-noresume", "running"]]), deps = fakeDeps(ctx, states);
  await pauseForUpdate(ctx, [{ kind: "task", id: "t-2-noresume", label: "b" }], deps);
  deps.clock.now += STOP_SETTLE_S;
  expect(await resumePaused(ctx, deps)).toEqual([]);
  expect(readPaused(ctx)).toEqual(["t-2-noresume"]);
  deps.clock.now += RESUME_GIVE_UP_S;
  await resumePaused(ctx, deps);
  expect(readPaused(ctx)).toEqual([]);
  expect(deps.lines.some(line => line.includes("could not resume t-2-noresume"))).toBe(true);
});

test("a stopped task whose process is still exiting is never resumed beside it", async () => {
  const ctx = context(), deps = fakeDeps(ctx, new Map([["t-1-a", "running"]])); let exiting = true;
  deps.exiting = () => exiting;
  await pauseForUpdate(ctx, [{ kind: "task", id: "t-1-a", label: "a" }], deps);
  expect(await resumePaused(ctx, deps)).toEqual([]); // cancelled a second later
  expect(readPaused(ctx)).toEqual(["t-1-a"]);
  exiting = false;
  expect(await resumePaused(ctx, deps)).toEqual(["t-1-a"]);
});

test("the production check sees a real process that has not exited yet", async () => {
  const { defaultPauseDeps } = await import("../src/update/desktop/pause");
  const { createTask, updateTask } = await import("../src/tasks/store");
  const ctx = context(); mkdirSync(ctx.pacerHome, { recursive: true });
  const task = createTask(ctx, { brief: { goal: "g", repo: roots.at(-1)! } as never, kind: null, requestedExecutor: null, timeoutS: 60 });
  const child = Bun.spawn(["sleep", "30"]);
  try {
    updateTask(ctx, task.id, t => { t.state = "stopped"; t.childPid = child.pid; });
    expect(await defaultPauseDeps.exiting!(ctx, task.id)).toBe(true);
    child.kill(); await child.exited;
    expect(await defaultPauseDeps.exiting!(ctx, task.id)).toBe(false);
  } finally { child.kill(); }
});

test("children stopped with their parent are recorded and resumed after it", async () => {
  const ctx = context(), states = new Map([["t-1-a", "running"], ["t-2-child", "queued"], ["t-3-done", "done"]]), deps = fakeDeps(ctx, states);
  deps.related = () => ["t-2-child", "t-3-done"];
  const stop = deps.stop; deps.stop = (c, id) => { stop(c, id); states.set("t-2-child", "stopped"); };
  await pauseForUpdate(ctx, [{ kind: "task", id: "t-1-a", label: "a" }], deps);
  expect(await resumePaused(ctx, deps)).toEqual(["t-1-a", "t-2-child"]);
});

test("a terminal that never closed is not duplicated, and a failed reopen is retried", async () => {
  const { pauseTerminals, resumeTerminals, readPausedTerminals } = await import("../src/update/desktop/pause");
  const ctx = context(), row = { id: "a", kind: "shell" as const, title: "a", cwd: "/", rev: 1 }; let live = [row], fail = true, opened = 0;
  const deps = { live: async () => live, close: async () => {}, reopen: async () => { if (fail) throw new Error("unmounted"); opened++; }, log: () => {} };
  await pauseTerminals(ctx, deps); await resumeTerminals(ctx, deps); // crashed before the close took effect
  expect([opened, readPausedTerminals(ctx).length]).toEqual([0, 0]);
  await pauseTerminals(ctx, deps); live = [];
  await resumeTerminals(ctx, deps); expect(readPausedTerminals(ctx)).toHaveLength(1);
  fail = false; await resumeTerminals(ctx, deps); expect([opened, readPausedTerminals(ctx).length]).toEqual([1, 0]);
});


test("level 1 ignores paused work, settled runs and older attempts; level 2 ignores everything", async () => {
  const ctx = context();
  const deps = fakeDeps(ctx, new Map([["t-1-a", "running"], ["t-2-b", "failed"], ["t-3-c", "running"]]), new Map([["t-3-c", 1]]));
  await pauseForUpdate(ctx, [{ kind: "task", id: "t-1-a", label: "a" }], deps);
  const paused = { kind: "task" as const, id: "t-1-a", label: "a" };
  const settledRun = { kind: "session" as const, id: "t-2-b/1", label: "b" };
  const liveRun = { kind: "session" as const, id: "t-3-c/1", label: "c" };
  const operation = { kind: "operation" as const, id: "op", label: "op" };
  const all = [paused, settledRun, liveRun, operation];
  expect(all.map(b => ignorableBlocker(ctx, b, 0, deps))).toEqual([false, false, false, false]);
  expect(all.map(b => ignorableBlocker(ctx, b, 1, deps))).toEqual([true, true, false, false]);
  expect(all.map(b => ignorableBlocker(ctx, b, 2, deps))).toEqual([true, true, true, true]);
});

test("level 1 keeps a live lease blocking even for paused work; it drops Orca leases only when the reservation then succeeds", async () => {
  const ctx = context();
  const paused = beginWorkSync(ctx, { kind: "task", id: "t-1-a", label: "Paused task" }); claimWorkSync(ctx, paused);
  const orca = beginWorkSync(ctx, { kind: "session", id: "w", label: "Orca worker" }); bindOrcaWorkSync(ctx, orca, { dispatchId: "d", terminal: "term" });
  const everything = () => true;
  expect((await reserveIdle(ctx, "tx-1")).blockers.map(b => b.label).sort()).toEqual(["Orca worker", "Paused task"]);
  // The paused task's process is still alive (this test process), so it keeps blocking.
  expect(await reserveIdle(ctx, "tx-1", { force: { level: 1, ignorable: everything } }))
    .toEqual({ reserved: false, blockers: [{ kind: "task", id: "t-1-a", label: "Paused task" }] });
  expect(admission(ctx).leases).toHaveLength(2);
  expect(admission(ctx).reservation).toBeNull();
  // Level 2: nothing blocks; the reservation stands alone, as the native helper requires.
  expect(await reserveIdle(ctx, "tx-1", { force: { level: 2, ignorable: everything } })).toEqual({ reserved: true, blockers: [] });
  expect(admission(ctx)).toMatchObject({ reservation: "tx-1", leases: [] });
});

test("level 1 drops an Orca lease and ignores stored runs it is told to", async () => {
  const ctx = context();
  const orca = beginWorkSync(ctx, { kind: "session", id: "w", label: "Orca worker" }); bindOrcaWorkSync(ctx, orca, { dispatchId: "d", terminal: "term" });
  const dir = join(ctx.pacerHome, "runs", "t-20261206-000000-dddd", "1");
  mkdirSync(dir, { recursive: true }); writeFileSync(join(dir, "pid"), String(process.pid));
  expect((await reserveIdle(ctx, "tx-2")).reserved).toBe(false);
  expect(await reserveIdle(ctx, "tx-2", { force: { level: 1, ignorable: b => b.id === "t-20261206-000000-dddd/1" } })).toEqual({ reserved: true, blockers: [] });
  expect(admission(ctx).leases).toEqual([]);
});

test("a pause record never looks like an open desktop transaction", async () => {
  const { desktopTransactionOpen } = await import("../src/update/desktop/store");
  const ctx = context();
  mkdirSync(join(ctx.pacerHome, "desktop-updates"), { recursive: true });
  const deps = fakeDeps(ctx, new Map([["t-1-a", "running"]]));
  await pauseForUpdate(ctx, [{ kind: "task", id: "t-1-a", label: "a" }], deps);
  expect(readPaused(ctx)).toEqual(["t-1-a"]);
  expect(desktopTransactionOpen(ctx)).toBe(false);
});

test("real terminals: a live shell is closed, then reopened in its folder under its title", async () => {
  const { pauseTerminals, resumeTerminals, readPausedTerminals, defaultTerminalDeps, hasPaused } = await import("../src/update/desktop/pause");
  const { createTerminal, listTerminals, closeTerminal } = await import("../src/terminal/workspace");
  const ctx = { ...context(), env: { PATH: process.env.PATH, HOME: roots.at(-1)!, SHELL: "/bin/sh" } as Record<string, string | undefined> };
  mkdirSync(ctx.pacerHome, { recursive: true, mode: 0o700 });
  const before = await createTerminal(ctx, { requestId: "open", kind: "shell", title: "My shell", cwd: roots.at(-1)! });
  try {
    for (let i = 0; i < 100 && !(await listTerminals(ctx)).some(t => t.live); i++) await Bun.sleep(50);
    expect(await pauseTerminals(ctx, defaultTerminalDeps)).toEqual([before.id]);
    expect((await listTerminals(ctx)).filter(t => t.live)).toEqual([]);
    expect(readPausedTerminals(ctx).map(t => t.title)).toEqual(["My shell"]);
    expect(await resumeTerminals(ctx, defaultTerminalDeps)).toEqual([before.id]);
    const after = (await listTerminals(ctx)).filter(t => t.id !== before.id);
    expect(after.map(t => [t.title, t.cwd])).toEqual([["My shell", before.cwd]]);
    expect(hasPaused(ctx)).toBe(false);
  } finally { for (const t of await listTerminals(ctx)) await closeTerminal(ctx, t.id, t.rev).catch(() => {}); }
}, 30000);

test("an action terminal is closed but never rerun, and a shell that cannot close is not reopened", async () => {
  const { pauseTerminals, resumeTerminals, readPausedTerminals } = await import("../src/update/desktop/pause");
  const ctx = context(), reopened: string[] = [], row = (id: string, kind: "shell" | "action") => ({ id, kind, title: id, cwd: "/", rev: 1 });
  let rows = [row("a", "shell"), row("login", "action"), row("stuck", "shell")];
  const deps = { live: async () => rows,
    close: async (_c: unknown, t: { id: string }) => { if (t.id === "stuck") throw new Error("busy"); if (t.id === "a") expect(readPausedTerminals(ctx).map(x => x.id)).toContain("a"); },
    reopen: async (_c: unknown, t: { id: string }) => { reopened.push(t.id); }, log: () => {} };
  expect(await pauseTerminals(ctx, deps)).toEqual(["a", "login"]);
  rows = rows.filter(t => t.id === "stuck"); // what the service lists once the others have closed
  await resumeTerminals(ctx, deps);
  expect(reopened).toEqual(["a"]);
});

test("nothing queued starts while an update stops work, and a crashed update frees the queue", async () => {
  const { markStopping, clearStopping, stoppingForUpdate } = await import("../src/update/desktop/pause");
  const { drainQueue } = await import("../src/tasks/drain");
  const { utimesSync } = await import("node:fs");
  const ctx = context(); mkdirSync(ctx.pacerHome, { recursive: true });
  markStopping(ctx);
  expect(stoppingForUpdate(ctx)).toBe(true);
  expect(await drainQueue(ctx, () => { throw new Error("launched"); })).toEqual([]);
  const old = Date.now() / 1000 - 60; utimesSync(join(ctx.pacerHome, "state", "desktop-update-stopping"), old, old);
  expect(stoppingForUpdate(ctx)).toBe(false);
  markStopping(ctx); clearStopping(ctx);
  expect(stoppingForUpdate(ctx)).toBe(false);
});

test("strays are the bundle's programs outside the desktop and service, plus enrolled work the service started", async () => {
  const { bundleStrays } = await import("../src/update/desktop/pause");
  const id = (pid: number) => ({ pid, bootId: "b", birth: `${pid}:0` });
  const p = (pid: number, parentPid: number, executable: string | null) => ({ process: id(pid), uid: 1, parentPid, name: "pacer", executable });
  const R = "/A/pacer.app/Contents/Resources/pacer";
  const all = [p(10, 1, "/A/pacer.app/Contents/MacOS/pacer"), p(20, 1, R), p(21, 20, R + "-core"), p(22, 21, R) /* plugin */, p(23, 21, R) /* session */,
    p(30, 1, R) /* pacer mcp */, p(40, 1, "/opt/homebrew/bin/pacer"), p(50, 1, "/A/pacer.app.old/x"), p(60, 1, null)];
  expect(bundleStrays(all, "/A/pacer.app", [id(10), id(20)], [id(23)], 21).map(x => x.pid)).toEqual([23, 30, 60]);
  // A reused pid is not the desktop or service it replaced.
  expect(bundleStrays([p(10, 1, R)], "/A/pacer.app", [{ ...id(10), birth: "1:0" }], [], 99).map(x => x.pid)).toEqual([10]);
});

test.skipIf(process.platform !== "darwin")("a real program running from the bundle is found and ended", async () => {
  const { bundleStrays } = await import("../src/update/desktop/pause");
  const { enumerateNativeProcesses } = await import("../src/update/desktop/native-os");
  const { signalSameProcess } = await import("../src/update/desktop/process-identity");
  const { copyFileSync, realpathSync } = await import("node:fs");
  context(); const app = join(realpathSync(roots.at(-1)!), "pacer.app"); mkdirSync(app);
  copyFileSync(process.execPath, join(app, "pacer"));
  const child = Bun.spawn([join(app, "pacer"), "-e", "setTimeout(()=>{},60000)"], { stdout: "ignore", stderr: "ignore" });
  try {
    await Bun.sleep(300);
    // The test runner started it, as the service does its sessions, so it counts only as enrolled work.
    const processes = enumerateNativeProcesses(), own = processes.find(x => x.process.pid === child.pid)!;
    expect(bundleStrays(processes, app, [], [], process.pid)).toEqual([]);
    const found = bundleStrays(processes, app, [], [own.process], process.pid);
    expect(found.map(x => x.pid)).toEqual([child.pid]);
    expect(signalSameProcess(found[0]!, "SIGKILL")).toBe(true);
    await child.exited;
  } finally { child.kill(9); }
});

test("work the user already retried is never run again, and a permanent refusal is reported at once", async () => {
  const ctx = context(), states = new Map([["t-1-a", "running"], ["t-2-b", "running"]]), deps = fakeDeps(ctx, states);
  await pauseForUpdate(ctx, [{ kind: "task", id: "t-1-a", label: "a" }, { kind: "task", id: "t-2-b", label: "b" }], deps);
  deps.superseded = (_c, id) => id === "t-1-a";
  deps.resume = async () => { throw Object.assign(new Error("attempt limit reached"), { code: "not_allowed" }); };
  expect(await resumePaused(ctx, deps)).toEqual([]);
  expect(readPaused(ctx)).toEqual([]);
  expect(deps.resumed).toEqual([]);
  expect(deps.lines.some(line => line.includes("could not resume t-2-b"))).toBe(true);
});
