import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx } from "../../test/helpers";
import { createTask } from "../../src/tasks/store";
import { encodeHeader } from "../../src/session/framing";
import { sessionDirectory } from "../../src/session/service";
/** Mirror the native session WebSocket route's offset parsing (previously src/serve/session-ws.ts). */
function parseFrom(raw: string | null): { from?: number; error?: string } {
  if (raw === null) return {};
  const from = Number(raw);
  // An empty or non-finite, fractional or negative-looking offset is rejected with 400.
  if (!Number.isSafeInteger(from) || from < 0 || raw === "") return { error: "invalid from offset" };
  return { from };
}
/** Mirror the offline-upgrade decision for a recorded, currently-live task directory. */
function upgradeDecision(ctx: ReturnType<typeof fakeCtx>, req: Request, id: string, upgrade: () => boolean): { status: number; body?: string } {
  if (req.method !== "GET") return { status: 405, body: "method not allowed" };
  // An unknown task makes sessionDirectory throw, which the native route answers as a 404.
  let dir: string | null;
  try {
    dir = sessionDirectory(ctx, id);
  } catch {
    return { status: 404, body: "Session not found" };
  }
  if (!dir) return { status: 409, body: "Live session unavailable" };
  if (!upgrade()) return { status: 426, body: "WebSocket upgrade required" };
  return { status: 101 };
}
export async function recordRoutes() {
  const ctx = fakeCtx(),
    task = createTask(ctx, {
      brief: { goal: "fixture", repo: ctx.home },
      kind: null,
      requestedExecutor: null,
      timeoutS: 10,
    });
  const dir = join(ctx.pacerHome, "runs", task.id, "1");
  mkdirSync(dir, { recursive: true });
  writeFileSync(
    join(dir, "session.log"),
    encodeHeader({ cols: 80, rows: 24, startedAt: 0, generation: 0 }),
  );
  const rows = [];
  for (const raw of [
    null,
    "",
    " ",
    "\ufeff",
    "\u0085",
    "0",
    "-0",
    "+1",
    "1.0",
    "1e2",
    "0x10",
    "0b10",
    "0o10",
    "01",
    "-1",
    "0.1",
    "Infinity",
    "NaN",
    "9007199254740991",
    "9007199254740992",
    "9007199254740990.9",
    "1_0",
  ]) {
    const parsed = parseFrom(raw),
      result = parsed.error
        ? { status: 400, body: parsed.error, from: null }
        : { status: 101, body: null, from: parsed.from === 0 ? 0 : (parsed.from ?? null) };
    rows.push({ raw, ...result });
  }
  const errors = [];
  for (const [method, id, upgrade] of [
    ["POST", task.id, true],
    ["GET", "unknown", true],
    ["GET", task.id, false],
  ] as const) {
    const result = upgradeDecision(
      ctx,
      new Request("http://localhost/session", { method }),
      id,
      () => upgrade,
    );
    errors.push({
      method,
      id: id === task.id ? "<task>" : id,
      upgrade,
      status: result.status,
      body: result.body ?? null,
    });
  }
  return { rows, errors };
}
if (import.meta.main)
  writeFileSync(
    new URL("../../test/fixtures/sessions/routes-parity.json", import.meta.url),
    JSON.stringify(await recordRoutes(), null, 2) + "\n",
  );