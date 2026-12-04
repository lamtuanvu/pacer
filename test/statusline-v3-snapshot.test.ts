import { afterEach, expect, test } from "bun:test";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { startServer } from "../src/serve/http";
import { lineFields, renderLine } from "../src/render/line";
import { toV2Snapshot } from "../src/api/v2-compat";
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

// The status line reads `/v3/snapshot` and projects it with toV2Snapshot (the same
// view `/v2/snapshot` serves), so its output does not change with the endpoint.
test("status line renders the same text from /v3/snapshot as from /v2/snapshot", async () => {
  const { url, h } = await serve();
  const v2 = await (await fetch(`${url}/v2/snapshot`, { headers: h })).json() as { snapshot: ClientSnapshot };
  const v3 = await (await fetch(`${url}/v3/snapshot`, { headers: h })).json() as { snapshot: Parameters<typeof toV2Snapshot>[0] };
  const fromV3 = toV2Snapshot(v3.snapshot) as unknown as ClientSnapshot;
  expect(lineFields(fromV3)).toEqual(lineFields(v2.snapshot));
  expect(renderLine(fromV3, { color: false })).toBe(renderLine(v2.snapshot, { color: false }));
});

// Fresh install: v3 counts setup:connect and setup:planner as attention; the v2 line did not.
test("the line's attention count ignores v3-only setup items", async () => {
  const { url, h } = await serve();
  const v3 = await (await fetch(`${url}/v3/snapshot`, { headers: h })).json() as { snapshot: Parameters<typeof toV2Snapshot>[0] };
  expect(v3.snapshot.counts.attention).toBeGreaterThan(1);
  expect(lineFields(toV2Snapshot(v3.snapshot) as unknown as ClientSnapshot).attention).toBe(1);
});
