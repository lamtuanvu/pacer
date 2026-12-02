import { expect, spyOn, test } from "bun:test";
import * as tasks from "../src/tasks/api";
import { startServer } from "../src/serve/http";
import { fakeCtx } from "./helpers";

// M3 B1.1: the Rust service owns supervision. The TypeScript service must not
// schedule a 5 s supervisor or start a supervision Worker; Core only answers
// the private loop effects the Rust loop still needs.

test("startServer no longer schedules a TypeScript supervision timer or worker", async () => {
  const ctx = fakeCtx({ which: () => null });
  const interval = globalThis.setInterval;
  const fiveSecondTimers: Array<() => void> = [];
  const timers = spyOn(globalThis, "setInterval").mockImplementation(((fn: () => void, ms: number) => {
    if (ms === 5000) fiveSecondTimers.push(fn);
    return interval(fn, ms);
  }) as typeof setInterval);
  const supervise = spyOn(tasks, "superviseTasks").mockImplementation(() => Promise.resolve());
  const server = startServer(() => ctx, { port: 0, listener: false, pumpMs: 0 });
  timers.mockRestore();
  try {
    expect(fiveSecondTimers).toHaveLength(0);
    expect(supervise).not.toHaveBeenCalled();
    await Bun.sleep(30);
    expect(supervise).not.toHaveBeenCalled();
    const response = await fetch(`http://127.0.0.1:${server.port}/health`, { signal: AbortSignal.timeout(500) });
    expect(response.status).toBe(200);
  } finally {
    server.stop();
    supervise.mockRestore();
  }
});

test("the worker-location module no longer exports a supervision worker", async () => {
  const location = await import("../src/serve/worker-location");
  expect("supervisionWorkerEntryURL" in location).toBe(false);
  expect(typeof location.backgroundWorkerEntryURL).toBe("function");
});
