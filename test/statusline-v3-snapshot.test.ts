import { afterEach, expect, test } from "bun:test";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { startServer } from "../src/serve/http";
import { lineFields, renderLine } from "../src/render/line";
import { toLineSnapshot } from "../src/api/line-view";
import type { ClientSnapshot } from "../src/view-model/snapshot";
import { fakeCtx } from "./helpers";

let stop: (() => void | Promise<void>) | undefined;
afterEach(async () => { await stop?.(); stop = undefined; });

async function serve() {
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  await Bun.write(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders:\n  claude-code: {}\n");
  const s = startServer(() => ctx, { port: 0, sseIntervalMs: 50, tailMs: 50, pumpMs: 0 });
  stop = s.stop;
  return { url: `http://127.0.0.1:${s.port}`, h: { authorization: `Bearer ${s.token}` } };
}

// The status line reads `/v3/snapshot` and projects it with toLineSnapshot, a private view.
test("status line renders from the /v3/snapshot projection", async () => {
  const { url, h } = await serve();
  const v3 = await (await fetch(`${url}/v3/snapshot`, { headers: h })).json() as { snapshot: Parameters<typeof toLineSnapshot>[0] };
  const line = toLineSnapshot(v3.snapshot) as unknown as ClientSnapshot;
  expect(typeof renderLine(line, { color: false })).toBe("string");
  expect(lineFields(line).attention).toBe(1);
});

// Fresh install: v3 counts setup:connect and setup:planner as attention; the line does not.
test("the line's attention count ignores v3-only setup items", async () => {
  const { url, h } = await serve();
  const v3 = await (await fetch(`${url}/v3/snapshot`, { headers: h })).json() as { snapshot: Parameters<typeof toLineSnapshot>[0] };
  expect(v3.snapshot.counts.attention).toBeGreaterThan(1);
  expect(lineFields(toLineSnapshot(v3.snapshot) as unknown as ClientSnapshot).attention).toBe(1);
});
