import { expect, test } from "bun:test";
import { createTask, updateTask } from "../src/tasks/store";
import { summarizeTask, superviseTask } from "../src/tasks/api";
import { startServer } from "../src/serve/http";
import { fakeCtx } from "./helpers";
import type { Ctx } from "../src/types";

const TOKEN = "s".repeat(64);

type Post = (body: string | undefined, headers?: Record<string, string>) => Promise<{ status: number; json: Record<string, unknown> }>;

async function withServer<T>(ctx: Ctx, run: (post: Post) => Promise<T>): Promise<T> {
  const s = startServer(() => ctx, { port: 0, pumpMs: 0, internal: { token: TOKEN }, listener: false });
  try {
    return await run(async (body, headers = { authorization: `Bearer ${TOKEN}` }) => {
      const r = await fetch(`http://127.0.0.1:${s.port}/_internal/loop-effects`, {
        method: "POST", headers: { host: `127.0.0.1:${s.port}`, "content-type": "application/json", ...headers }, body,
      });
      const text = await r.text();
      let json: Record<string, unknown> = {};
      try { json = JSON.parse(text) as Record<string, unknown>; } catch { /* plain-text refusals */ }
      return { status: r.status, json };
    });
  } finally { await s.stop(); }
}

function ctx(): Ctx {
  return fakeCtx();
}

test("the loop-effects route is bearer-only and answers live workers", async () => {
  const c = ctx();
  await withServer(c, async post => {
    expect((await post("{}", {})).status).toBe(401);
    const live = await post(JSON.stringify({ request: { kind: "supervise.live-workers" } }));
    expect(live.status).toBe(200);
    expect(live.json).toEqual({ result: { released: [] } });
    const unknown = await post(JSON.stringify({ request: { kind: "does.not.exist" } }));
    expect(unknown.status).toBe(400);
    expect(unknown.json.error).toMatchObject({ code: "invalid_input", message: "unknown loop effect" });
    const cookie = await post(JSON.stringify({ request: { kind: "supervise.live-workers" } }),
      { authorization: `Bearer ${TOKEN}`, "x-pacer-auth": "cookie" });
    expect(cookie.status).toBe(403);
  });
});

test("supervise.stop-reconcile returns the same summary as the direct TS call", async () => {
  const c = ctx();
  const task = createTask(c, {
    brief: { goal: "provider stop", repo: "/repo" }, kind: "task", requestedExecutor: "pacer-exec-direct", timeoutS: 60,
  });
  updateTask(c, task.id, t => {
    t.state = "running";
    t.executor = "pacer-exec-direct";
  });
  const supervised = await superviseTask(c, task.id);
  expect(supervised).not.toBeNull();
  const expected = summarizeTask(supervised!);
  await withServer(c, async post => {
    const reply = await post(JSON.stringify({ request: { kind: "supervise.stop-reconcile", id: task.id } }));
    expect(reply.status).toBe(200);
    expect(reply.json.result).toEqual(expected);
  });
});
