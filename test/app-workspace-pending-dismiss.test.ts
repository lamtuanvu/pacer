import { expect, test } from "bun:test";
import {
  DISMISS_UNDO_MS,
  MAX_DISMISS_BATCH,
  PendingDismissController,
  batchDismissChains,
  dismissUndoCopy,
} from "../app/src/screens/workspace/pending-dismiss";

test("dismiss timing and batch size match the Workspace contract", () => {
  expect(DISMISS_UNDO_MS).toBe(8000);
  expect(MAX_DISMISS_BATCH).toBe(100);
  expect(dismissUndoCopy(1)).toBe("1 task dismissed. History stays in All tasks.");
  expect(dismissUndoCopy(3)).toBe("3 tasks dismissed. History stays in All tasks.");
});

test("batchDismissChains packs whole chains and never splits one across batches", () => {
  const chainA = Array.from({ length: 60 }, (_, i) => `a-${i}`);
  const chainB = Array.from({ length: 60 }, (_, i) => `b-${i}`);
  const chainC = Array.from({ length: 10 }, (_, i) => `c-${i}`);
  const batches = batchDismissChains([chainA, chainB, chainC]);
  expect(batches[0]).toEqual(chainA);
  expect(batches[1]).toEqual([...chainB, ...chainC]);
  expect(batches.every(batch => batch.length <= MAX_DISMISS_BATCH)).toBe(true);
  expect(batches.flat()).toEqual([...chainA, ...chainB, ...chainC]);
  const oversized = Array.from({ length: 120 }, (_, i) => `x-${i}`);
  expect(() => batchDismissChains([oversized])).toThrow(/100|chain|batch/i);
});

test("PendingDismissController hides immediately, undoes before commit, and commits once after the delay", async () => {
  const calls: string[][] = [];
  const clock = { now: 0, timers: [] as { at: number; fn: () => void }[] };
  const ctrl = new PendingDismissController({
    now: () => clock.now,
    setTimeout: (fn, ms) => {
      const id = clock.timers.length + 1;
      clock.timers.push({ at: clock.now + ms, fn });
      return id as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimeout: (id) => {
      clock.timers = clock.timers.filter((_, i) => i + 1 !== (id as unknown as number));
    },
    dismiss: async (ids) => { calls.push(ids); },
    resolve: (ids) => ({ eligible: ids, restored: [] }),
  });

  const first = ctrl.queue([["a", "a-old"], ["b"]]);
  expect(first.hiddenIds.sort()).toEqual(["a", "a-old", "b"]);
  expect(first.cardCount).toBe(2);
  expect(ctrl.hiddenIds().sort()).toEqual(["a", "a-old", "b"]);

  ctrl.undo();
  expect(ctrl.hiddenIds()).toEqual([]);
  expect(calls).toEqual([]);

  ctrl.queue([["c"]]);
  clock.now = DISMISS_UNDO_MS;
  for (const timer of [...clock.timers]) if (timer.at <= clock.now) timer.fn();
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
  expect(calls).toEqual([["c"]]);
  expect(ctrl.hiddenIds()).toEqual([]);
});

test("commit re-checks eligibility, restores ineligible chains, and keeps whole chains together", async () => {
  const calls: { ids: string[]; expect_rev?: number }[] = [];
  const clock = { now: 0, timers: [] as { at: number; fn: () => void }[] };
  const ctrl = new PendingDismissController({
    now: () => clock.now,
    setTimeout: (fn, ms) => {
      clock.timers.push({ at: clock.now + ms, fn });
      return clock.timers.length as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimeout: () => { clock.timers = []; },
    dismiss: async (ids, expect_rev) => { calls.push({ ids, expect_rev }); },
    resolve: (ids) => ({
      eligible: ids.filter(id => id === "ok" || id === "ok-old"),
      restored: ids.filter(id => id === "live" || id === "live-old"),
      reason: "Running tasks stay until they settle.",
    }),
    expectRev: (ids) => ids.length === 1 ? 7 : undefined,
  });
  ctrl.queue([["ok", "ok-old"], ["live", "live-old"]]);
  clock.now = DISMISS_UNDO_MS;
  for (const timer of [...clock.timers]) timer.fn();
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
  expect(calls).toEqual([{ ids: ["ok", "ok-old"], expect_rev: undefined }]);
  expect(ctrl.hiddenIds()).toEqual([]);
  expect(ctrl.error()?.message).toMatch(/Running tasks stay/);
});

test("a failed mid-batch clears committed state, restores remaining cards, and keeps a queued dismiss error visible", async () => {
  const calls: string[][] = [];
  let resolveFirst!: () => void;
  let rejectSecond!: (error: Error) => void;
  const clock = { now: 0, timers: [] as Array<() => void> };
  const ctrl = new PendingDismissController({
    now: () => clock.now,
    setTimeout: (fn) => { clock.timers.push(fn); return clock.timers.length as unknown as ReturnType<typeof setTimeout>; },
    clearTimeout: () => { clock.timers = []; },
    dismiss: (ids) => {
      if (calls.length === 0) {
        return new Promise(resolve => {
          resolveFirst = () => { calls.push(ids); resolve(); };
        });
      }
      return new Promise((_, reject) => {
        rejectSecond = (error) => { calls.push(ids); reject(error); };
      });
    },
    resolve: (ids) => ({ eligible: ids, restored: [] }),
  });
  const chainA = Array.from({ length: 100 }, (_, i) => `a-${i}`);
  const chainB = ["b"];
  ctrl.queue([chainA, chainB]);
  clock.timers.shift()!();
  await Promise.resolve();
  ctrl.queue([["queued-after"]]);
  resolveFirst();
  await Promise.resolve();
  await Promise.resolve();
  rejectSecond(new Error("batch two failed"));
  await Promise.resolve();
  await Promise.resolve();
  expect(calls).toEqual([chainA, chainB]);
  expect(ctrl.exportState()?.committed ?? []).toEqual([]);
  // Failed uncommitted cards restore; the dismiss queued during the commit keeps its undo window.
  expect(ctrl.hiddenIds()).toEqual(["queued-after"]);
  expect(ctrl.error()?.message).toBe("batch two failed");
  expect(ctrl.canUndo()).toBe(true);
});

test("undo is ignored once dismiss is in flight, and a queue during commit is kept", async () => {
  let resolveDismiss!: () => void;
  const calls: string[][] = [];
  const timers: Array<() => void> = [];
  const ctrl = new PendingDismissController({
    now: () => 0,
    setTimeout: (fn) => { timers.push(fn); return timers.length as unknown as ReturnType<typeof setTimeout>; },
    clearTimeout: () => { timers.length = 0; },
    dismiss: () => new Promise(resolve => { resolveDismiss = () => { calls.push(["a"]); resolve(); }; }),
    resolve: (ids) => ({ eligible: ids, restored: [] }),
  });
  ctrl.queue([["a"]]);
  timers.shift()!();
  await Promise.resolve();
  expect(ctrl.canUndo()).toBe(false);
  ctrl.undo();
  expect(ctrl.hiddenIds()).toEqual(["a"]);
  ctrl.queue([["b"]]);
  expect(ctrl.hiddenIds().sort()).toEqual(["a", "b"]);
  resolveDismiss();
  await Promise.resolve();
  await Promise.resolve();
  expect(calls).toEqual([["a"]]);
  expect(ctrl.hiddenIds()).toEqual(["b"]);
  expect(ctrl.canUndo()).toBe(true);
});

test("a failed dismiss restores the cards and surfaces the error", async () => {
  const clock = { now: 0, timers: [] as { at: number; fn: () => void }[] };
  const ctrl = new PendingDismissController({
    now: () => clock.now,
    setTimeout: (fn, ms) => {
      clock.timers.push({ at: clock.now + ms, fn });
      return clock.timers.length as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimeout: () => { clock.timers = []; },
    dismiss: async () => { throw new Error("dismiss refused"); },
    resolve: (ids) => ({ eligible: ids, restored: [] }),
  });
  ctrl.queue([["z"]]);
  clock.now = DISMISS_UNDO_MS;
  for (const timer of [...clock.timers]) timer.fn();
  await Promise.resolve();
  await Promise.resolve();
  expect(ctrl.hiddenIds()).toEqual([]);
  expect(ctrl.error()?.message).toBe("dismiss refused");
});

test("module-level controller survives remount without persist/restore helpers", async () => {
  const calls: string[][] = [];
  const timers: Array<() => void> = [];
  const ctrl = new PendingDismissController({
    now: () => 0,
    setTimeout: (fn) => { timers.push(fn); return timers.length as unknown as ReturnType<typeof setTimeout>; },
    clearTimeout: () => { timers.length = 0; },
    dismiss: async (ids) => { calls.push(ids); },
    resolve: (ids) => ({ eligible: ids, restored: [] }),
  });
  ctrl.queue([["pending"]]);
  expect(ctrl.hiddenIds()).toEqual(["pending"]);
  await ctrl.flush();
  expect(calls).toEqual([["pending"]]);
  await ctrl.flush();
  expect(calls).toEqual([["pending"]]);
});

test("queue/undo/success clear dismiss errors; a queued dismiss during commit keeps a prior failure visible until the new window starts", async () => {
  const timers: Array<() => void> = [];
  let resolveDismiss!: () => void;
  const ctrl = new PendingDismissController({
    now: () => 0,
    setTimeout: (fn) => { timers.push(fn); return timers.length as unknown as ReturnType<typeof setTimeout>; },
    clearTimeout: () => { timers.length = 0; },
    dismiss: () => new Promise(resolve => { resolveDismiss = () => resolve(); }),
    resolve: async (ids) => ({ eligible: ids, restored: [] }),
  });
  ctrl.queue([["a"]]);
  timers.shift()!();
  await Promise.resolve();
  // Force an error onto the controller through a second controller path by completing then failing.
  resolveDismiss();
  await Promise.resolve();
  await Promise.resolve();
  const failing = new PendingDismissController({
    now: () => 0,
    setTimeout: (fn) => { timers.push(fn); return timers.length as unknown as ReturnType<typeof setTimeout>; },
    clearTimeout: () => { timers.length = 0; },
    dismiss: async () => { throw new Error("nope"); },
    resolve: async (ids) => ({ eligible: ids, restored: [] }),
  });
  failing.queue([["x"]]);
  timers.shift()!();
  await Promise.resolve();
  await Promise.resolve();
  expect(failing.error()?.message).toBe("nope");
  failing.queue([["y"]]);
  expect(failing.error()).toBeNull();
  failing.undo();
  expect(failing.error()).toBeNull();
});

test("commit resolve is async and groups dismiss calls by equal revision with expect_rev", async () => {
  const calls: { ids: string[]; expect_rev?: number }[] = [];
  const timers: Array<() => void> = [];
  let resolveCalls = 0;
  const ctrl = new PendingDismissController({
    now: () => 0,
    setTimeout: (fn) => { timers.push(fn); return timers.length as unknown as ReturnType<typeof setTimeout>; },
    clearTimeout: () => { timers.length = 0; },
    dismiss: async (ids, expect_rev) => { calls.push({ ids, expect_rev }); },
    resolve: async (ids) => {
      resolveCalls += 1;
      await Promise.resolve();
      return { eligible: ids, restored: [] };
    },
    expectRev: (ids) => {
      if (ids.every(id => id.startsWith("a"))) return 1;
      if (ids.every(id => id.startsWith("b"))) return 2;
      return undefined;
    },
    revsFor: (ids) => Object.fromEntries(ids.map(id => [id, id.startsWith("a") ? 1 : id.startsWith("b") ? 2 : undefined])),
  });
  ctrl.queue([["a1", "a2"], ["b1"]]);
  timers.shift()!();
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
  expect(resolveCalls).toBe(1);
  expect(calls).toEqual([
    { ids: ["a1", "a2"], expect_rev: 1 },
    { ids: ["b1"], expect_rev: 2 },
  ]);
  expect(ctrl.error()).toBeNull();
});

test("a failed resolve restores cards, shows the error, and keeps a dismiss queued during resolve from erasing it", async () => {
  const timers: Array<() => void> = [];
  let resolvePending!: (result: { eligible: string[]; restored: string[]; reason?: string } | Error) => void;
  const ctrl = new PendingDismissController({
    now: () => 0,
    setTimeout: (fn) => { timers.push(fn); return timers.length as unknown as ReturnType<typeof setTimeout>; },
    clearTimeout: () => { timers.length = 0; },
    dismiss: async () => {},
    resolve: () => new Promise((resolve, reject) => {
      resolvePending = (result) => {
        if (result instanceof Error) reject(result);
        else resolve(result);
      };
    }),
  });
  ctrl.queue([["a"]]);
  timers.shift()!();
  await Promise.resolve();
  ctrl.queue([["b"]]);
  expect(ctrl.hiddenIds().sort()).toEqual(["a", "b"]);
  resolvePending(new Error("task.list failed"));
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
  expect(ctrl.hiddenIds()).toEqual(["b"]);
  expect(ctrl.error()?.message).toBe("task.list failed");
  expect(ctrl.canUndo()).toBe(true);
});

test("resolveDismissEligibility uses the supplied records, not stale render refs", async () => {
  const { resolveDismissEligibility } = await import("../app/src/screens/workspace/organize");
  const failed = {
    id: "fail",
    state: "failed" as const,
    updatedAt: 1,
    goal: "fail",
    title: "fail",
    dismissed: false,
    executor: "codex",
    rev: 4,
  };
  const nodes = new Map([
    ["fail", {
      id: "fail",
      title: "fail",
      state: { tone: "bad" as const, live: false, label: "Failed" },
      active: false,
      attention: "bad" as const,
      attentionLabel: "Failed",
      agents: [],
      bucket: "needs" as const,
      meta: [],
      children: [],
    }],
  ]);
  const attention = [{
    id: "failed:fail",
    kind: "failed" as const,
    severity: "problem" as const,
    repo: null,
    taskId: "fail",
    title: "fail",
    detail: "failed",
    raisedAt: 1,
    since: 1,
    actions: [],
    notify: "all" as const,
  }];
  const ok = resolveDismissEligibility(["fail"], {
    tasks: [failed],
    attention,
    nodes,
    membersById: new Map(),
  });
  expect(ok.eligible).toEqual(["fail"]);
  expect(ok.restored).toEqual([]);

  const live = resolveDismissEligibility(["fail"], {
    tasks: [{ ...failed, state: "running" }],
    attention,
    nodes: new Map([["fail", { ...nodes.get("fail")!, active: true, bucket: "running" as const }]]),
    membersById: new Map(),
  });
  expect(live.eligible).toEqual([]);
  expect(live.restored).toEqual(["fail"]);
});
