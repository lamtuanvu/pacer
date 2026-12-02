import { expect, test } from "bun:test";
import { existsSync, readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { startServer } from "../src/serve/http";
import { publish } from "../src/link/publish";
import { createTask, listTasks } from "../src/tasks/store";
import { fakeCtx, tmpDir } from "./helpers";

/** The background worker mirrors its health here so diagnostics and tests can read it. */
function diagPath(ctx: ReturnType<typeof fakeCtx>): string {
  return join(ctx.pacerHome, "state", "background-worker.json");
}
function readDiag(ctx: ReturnType<typeof fakeCtx>): { state?: string; restarts?: number; lastError?: string | null; lastHeartbeatAt?: number; loops?: Record<string, { at: number; ok: boolean }>; managed?: string[] } | null {
  try { return JSON.parse(readFileSync(diagPath(ctx), "utf8")); } catch { return null; }
}
const outboxPath = (ctx: ReturnType<typeof fakeCtx>) => join(ctx.pacerHome, "link", "outbox.jsonl");
function readTaskId(ctx: ReturnType<typeof fakeCtx>): string {
  return listTasks(ctx, 1)[0]!.id;
}
function outboxHasTask(ctx: ReturnType<typeof fakeCtx>): boolean {
  return existsSync(outboxPath(ctx)) && readFileSync(outboxPath(ctx), "utf8").includes('"type":"task"');
}
async function waitFor(fn: () => boolean, timeoutMs = 8000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (fn()) return;
    await Bun.sleep(25);
  }
  throw new Error("condition not met within " + timeoutMs + "ms");
}
/** A strategy lets the worker's pump compute status and reach the per-task loop. */
function withStrategy(ctx: ReturnType<typeof fakeCtx>): void {
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders:\n  claude-code: {}\n");
}

test("periodic loops run in the background worker", async () => {
  const ctx = fakeCtx({ which: () => null });
  withStrategy(ctx);
  createTask(ctx, { brief: { goal: "g", repo: ctx.home }, kind: null, requestedExecutor: null, timeoutS: 60 });
  const server = startServer(() => ctx, { bgStopGraceMs: 1000, port: 0, listener: false, backgroundWorker: true, pumpMs: 25 });
  try {
    // A real worker is spawned and takes over the periodic loops. Its first heartbeat can arrive
    // before the message naming the loops it manages, so wait for both.
    await waitFor(() => readDiag(ctx)?.state === "running" && !!readDiag(ctx)?.managed?.length);
    const diag = readDiag(ctx)!;
    // The link pump and queue drain now run in the Rust service; the worker
    // manages the other five loop families.
    for (const name of ["broker", "sweep", "certification", "usage", "observations"]) {
      expect(diag.managed).toContain(name);
    }
    expect(diag.managed).not.toContain("pump");
    expect(server.backgroundWorker()).toBeDefined();
  } finally { await server.stop(); }
});

test("a blocked worker tick does not delay /health or a task.get", async () => {
  const ctx = fakeCtx({ which: () => null });
  withStrategy(ctx);
  for (let i = 0; i < 60; i++) {
    createTask(ctx, { brief: { goal: `g${i}`, repo: ctx.home }, kind: null, requestedExecutor: null, timeoutS: 60 });
  }
  const server = startServer(() => ctx, { bgStopGraceMs: 1000, port: 0, listener: false, backgroundWorker: true, pumpMs: 20 });
  await waitFor(() => readDiag(ctx)?.state === "running");
  const request = (path: string, init?: RequestInit) => fetch(`http://127.0.0.1:${server.port}${path}`, {
    headers: { Authorization: `Bearer ${server.token}`, "content-type": "application/json" },
    ...init,
    signal: AbortSignal.timeout(800),
  });
  try {
    // Let the worker run several pump rounds (real work over 60 tasks) meanwhile the request thread stays free.
    await Bun.sleep(250);
    for (let i = 0; i < 5; i++) {
      const started = performance.now();
      const health = await request("/health");
      expect(health.status).toBe(200);
      expect(performance.now() - started).toBeLessThan(400);
    }
    const started = performance.now();
    const got = await request("/v3/ops/task.get", { method: "POST", body: JSON.stringify({ id: readTaskId(ctx) }) });
    expect(got.status).toBe(200);
    expect((await got.json()).result?.id).toBeDefined();
    expect(performance.now() - started).toBeLessThan(700);
  } finally { await server.stop(); }
});

test("the worker restarts after it dies and diagnostics show it", async () => {
  const ctx = fakeCtx({ which: () => null });
  const server = startServer(() => ctx, { bgStopGraceMs: 1000, port: 0, listener: false, backgroundWorker: true, pumpMs: 0 });
  try {
    await waitFor(() => readDiag(ctx)?.state === "running");
    const worker = server.backgroundWorker();
    expect(worker).toBeDefined();
    worker!.terminate();
    await waitFor(() => {
      const diag = readDiag(ctx);
      return diag !== null && (diag.restarts ?? 0) >= 1 && diag.state === "running";
    }, 20000);
    const diag = readDiag(ctx)!;
    expect(diag.restarts).toBeGreaterThanOrEqual(1);
    // A fresh start resets the silence clock: lastHeartbeatAt is stamped at start,
    // not only on the first heartbeat (so a silent worker is detected promptly).
    expect(Date.now() - (diag.lastHeartbeatAt ?? 0)).toBeLessThan(5000);
  } finally { await server.stop(); }
});

test("a worker that stops heartbeating is restarted by silent-tick counting", async () => {
  const ctx = fakeCtx({ which: () => null });
  // The worker's heartbeat interval is far longer than the test; silence is
  // detected by counting monitor ticks without a heartbeat, not wall-clock time.
  const server = startServer(() => ctx, { bgStopGraceMs: 1000,
    port: 0, listener: false, backgroundWorker: true, pumpMs: 0,
    bgMonitorMs: 20, bgSilenceTicks: 3, bgHeartbeatMs: 60_000,
  });
  try {
    await waitFor(() => {
      const d = readDiag(ctx);
      return d !== null && (d.restarts ?? 0) >= 1 && (d.lastError ?? "").includes("went silent");
    }, 8000);
    expect(readDiag(ctx)!.restarts).toBeGreaterThanOrEqual(1);
  } finally { await server.stop(); }
});

test("the worker stops gracefully and closes itself on a stop message", async () => {
  const dir = tmpDir();
  const worker = new Worker(new URL("../src/serve/background-worker.ts", import.meta.url), { type: "module" });
  let started = false, stoppedMsg = false, closed = false;
  worker.onmessage = (event: MessageEvent<Record<string, unknown>>) => {
    const d = event.data ?? {};
    if (d.type === "heartbeat") started = true;
    if (d.type === "stopped") stoppedMsg = true;
  };
  worker.onerror = () => { /* a loop error must not stop the worker */ };
  worker.addEventListener("close", () => { closed = true; });
  try {
    worker.postMessage({ type: "init", pacerHome: dir, env: {}, selfCommand: ["bun", "run"], pumpMs: 0, heartbeatMs: 30 });
    await waitFor(() => started, 4000);
    // Ask it to stop: the worker must finish its current loop (release file locks)
    // and close itself, without the parent calling terminate().
    worker.postMessage({ type: "stop" });
    await waitFor(() => stoppedMsg && closed, 4000);
    expect(stoppedMsg).toBe(true);
    expect(closed).toBe(true);
  } finally {
    try { worker.terminate(); } catch { /* already closed */ }
  }
});

test("the usage loop runs in the worker and the main thread stays healthy", async () => {
  const ctx = fakeCtx({ which: () => null });
  withStrategy(ctx);
  const server = startServer(() => ctx, { bgStopGraceMs: 1000,
    port: 0, listener: false, backgroundWorker: true, pumpMs: 0, bgUsageMs: 40,
  });
  try {
    await waitFor(() => readDiag(ctx)?.state === "running");
    await waitFor(() => readDiag(ctx)?.loops?.usage?.at !== undefined, 8000);
    expect(readDiag(ctx)!.loops!.usage!.ok).toBe(true);
    // The main thread remains responsive after the worker's usage refresh.
    const res = await fetch(`http://127.0.0.1:${server.port}/health`, {
      headers: { Authorization: `Bearer ${server.token}` }, signal: AbortSignal.timeout(1000) });
    expect(res.status).toBe(200);
  } finally { await server.stop(); }
});

test("SSE wakes on an outbox publish", async () => {
  const ctx = fakeCtx({ which: () => null });
  withStrategy(ctx);
  const server = startServer(() => ctx, { bgStopGraceMs: 1000, port: 0, listener: false, backgroundWorker: true, pumpMs: 25 });
  try {
    await waitFor(() => readDiag(ctx)?.state === "running");
    const response = await fetch(`http://127.0.0.1:${server.port}/v3/events`, {
      headers: { Authorization: `Bearer ${server.token}` },
      signal: AbortSignal.timeout(8000),
    });
    expect(response.status).toBe(200);
    const reader = response.body!.getReader();
    const decoder = new TextDecoder();
    // The Rust pump now owns task publication; publish the same envelope it
    // would to verify the SSE wake on the request thread.
    await publish(ctx, [{ type: "task", data: {
      id: "t-20260101-000000-aaaa", state: "queued", goal: "sse-target", title: "sse-target",
      updatedAt: ctx.now, executor: null, backend: null, worktree: null, acceptanceState: "none",
    } } as never]);
    let buffer = "";
    const deadline = Date.now() + 8000;
    let sawTask = false;
    while (Date.now() < deadline && !sawTask) {
      const part = await reader.read();
      if (part.done) break;
      buffer += decoder.decode(part.value, { stream: true });
      sawTask = buffer.includes("event: task");
    }
    reader.cancel();
    expect(sawTask).toBe(true);
  } finally { await server.stop(); }
});
test("server stop waits for worker close and persists stopped diagnostics", async () => {
  const ctx = fakeCtx({ which: () => null });
  const server = startServer(() => ctx, { bgStopGraceMs: 1000, port: 0, listener: false, backgroundWorker: true, pumpMs: 0 });
  try {
    await waitFor(() => readDiag(ctx)?.state === "running");
    const worker = server.backgroundWorker()!;
    let closed = false;
    worker.addEventListener("close", () => { closed = true; });
    await server.stop();
    expect(closed).toBe(true);
    expect(readDiag(ctx)?.state).toBe("stopped");
  } finally { await server.stop(); }
});

test("server stop bounds an unresponsive worker by the grace period", async () => {
  const ctx = fakeCtx({ which: () => null });
  const server = startServer(() => ctx, { port: 0, listener: false, backgroundWorker: true,
    pumpMs: 0, bgStopGraceMs: 100 });
  try {
    await waitFor(() => readDiag(ctx)?.state === "running");
    // Drop the stop request to simulate a worker that cannot handle messages.
    server.backgroundWorker()!.postMessage = () => {};
    const started = performance.now();
    await server.stop();
    expect(performance.now() - started).toBeGreaterThanOrEqual(90);
    expect(performance.now() - started).toBeLessThan(2000);
    expect(readDiag(ctx)?.state).toBe("stopped");
  } finally { await server.stop(); }
});

test("SSE tail delivers a post-connect update within one second", async () => {
  const ctx = fakeCtx({ which: () => null });
  withStrategy(ctx);
  const taskEvent = (title: string) => ({ type: "task", data: {
    id: "t-20260101-000000-bbbb", state: "done", goal: "fast-event", title,
    updatedAt: ctx.now, executor: null, backend: null, worktree: null, acceptanceState: "none",
  } } as never);
  await publish(ctx, [taskEvent("fast-event")]);
  const server = startServer(() => ({ ...ctx, now: Date.now() / 1000 }), {
    bgStopGraceMs: 1000, port: 0, listener: false, backgroundWorker: true, sseIntervalMs: 10_000,
  });
  const abort = new AbortController();
  try {
    await waitFor(() => outboxHasTask(ctx));
    const response = await fetch(`http://127.0.0.1:${server.port}/v3/events`, {
      headers: { Authorization: `Bearer ${server.token}` }, signal: abort.signal,
    });
    const reader = response.body!.getReader();
    const started = performance.now();
    await publish(ctx, [taskEvent("fast-event-updated")]);
    const seen = (async () => {
      let text = "";
      const decoder = new TextDecoder();
      while (true) {
        const next = await reader.read();
        if (next.done) return false;
        text += decoder.decode(next.value, { stream: true });
        if (text.includes('"title":"fast-event-updated"')) return true;
      }
    })();
    expect(await Promise.race([seen, Bun.sleep(1000).then(() => false)])).toBe(true);
    expect(performance.now() - started).toBeLessThan(1000);
    await reader.cancel();
  } finally { abort.abort(); await server.stop(); }
});

test("held worker preparation returns request conflict while health remains responsive", async () => {
  const { preparationWorker } = await import("./task-preparation-worker-helper");
  const ctx = fakeCtx({ which: () => null });
  const task = createTask(ctx, { brief: { goal: "contention", repo: ctx.home }, kind: null, requestedExecutor: null, timeoutS: 60 });
  const server = startServer(() => ctx, { port: 0, listener: false, backgroundWorker: true, pumpMs: 0, bgStopGraceMs: 1000 });
  const w = preparationWorker(ctx, task.id);
  const request = (path: string, body?: unknown) => fetch(`http://127.0.0.1:${server.port}${path}`, {
    method: body ? "POST" : "GET",
    headers: { Authorization: `Bearer ${server.token}`, "content-type": "application/json" },
    body: body ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(1000),
  });
  try {
    w.send("prepare");
    expect((await w.wait("held")).type).toBe("held");
    // Release only after both HTTP responses: a synchronous lock wait cannot
    // pass by merely waiting for the worker to finish its preparation.
    const started = performance.now();
    const mutation = request("/v3/ops/task.stop", { id: task.id });
    const health = await request("/health");
    expect(health.status).toBe(200);
    expect(performance.now() - started).toBeLessThan(500);
    const response = await mutation;
    expect(response.status).toBe(409);
    expect((await response.json()).error.code).toBe("conflict");
    w.send("release");
    expect((await w.wait("done")).type).toBe("done");
    const retry = await request("/v3/ops/task.stop", { id: task.id });
    expect(retry.status).toBe(200);
    expect(listTasks(ctx).find(t => t.id === task.id)?.state).toBe("stopped");
  } finally { w.send("release"); w.worker.terminate(); await server.stop(); }
});
