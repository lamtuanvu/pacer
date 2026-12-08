// The person's override and approval from a terminal, against a running service: the CLI is a client of the service.
import { afterAll, beforeAll, expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import type { ProjectState } from "../src/canvas/scan";
import { canvasCmd } from "../src/commands/canvas";
import { shutdownPlugins } from "../src/plugins";
import { startServer } from "../src/serve/http";
import type { Ctx } from "../src/types";
import { tmpDir } from "./helpers";
import { checkHome, enableChecker, installChecker } from "./fixtures/canvas-check-plugins";

let ctx: Ctx, server: ReturnType<typeof startServer>, id: string;
const entry = (b: string) => ({ id: b, file: `${b}.html`, title: b, x: 0, y: 0, w: 400, h: 300, status: "draft" });

beforeAll(async () => {
  ctx = checkHome();
  installChecker(ctx, "fx-check-a");
  await enableChecker(ctx, "fx-check-a");
  const root = join(realpathSync(tmpDir()), "design", "app");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", kind: "fx-kind", boards: ["a", "b", "c"].map(entry) }));
  for (const b of ["a", "b", "c"]) writeFileSync(join(root, `${b}.html`), "FAIL");
  id = ((await callOp(ctx, "canvas.project.open", { path: root }, { participant: "human" })) as ProjectState).project.id;
  server = startServer(() => ({ ...ctx, now: Date.now() / 1000 }), { port: 0, pumpMs: 0 });
  ctx.env.PACER_PORT = String(server.port);
});
afterAll(async () => { server.stop(); await shutdownPlugins(ctx); });

const as = (env: Record<string, string>): Ctx => ({ ...ctx, env: { ...ctx.env, ...env } });
const set = (who: Ctx, board: string, args: string[], isTTY: boolean) => canvasCmd(["board", "set", id, board, ...args], who, { isTTY } as never);

test("a person at a terminal overrides findings on ready and on approved through the running service", async () => {
  const blocked = await set(ctx, "a", ["--status", "ready"], true);
  expect(blocked.code).not.toBe(0);
  expect(blocked.err).toMatch(/blocking finding/);
  const ready = await set(ctx, "a", ["--status", "ready", "--override-findings"], true);
  expect(ready.err).toBe("");
  expect(ready.code).toBe(0);
  expect(((await callOp(ctx, "canvas.project.get", { id })) as ProjectState).boards.find(b => b.id === "a")!.status).toBe("ready");
  const approved = await set(ctx, "b", ["--status", "approved", "--override-findings"], true);
  expect(approved.err).toBe("");
  expect(approved.code).toBe(0);
});

test("agents, planners and a call without a terminal cannot override, with the service running", async () => {
  for (const [who, tty] of [[ctx, false], [as({ PACER_PLANNER_SESSION: "claude-code:abc" }), true], [as({ PACER_ROLE: "orchestrator" }), true]] as const) {
    const r = await set(who, "c", ["--status", "ready", "--override-findings"], tty);
    expect(r.code).not.toBe(0);
    expect(r.err).toMatch(/person|not allowed|not_allowed|run-grant/i);
  }
  expect(((await callOp(ctx, "canvas.project.get", { id })) as ProjectState).boards.find(b => b.id === "c")!.status).toBe("draft");
});

test("a person's terminal call leaves no app session behind", async () => {
  const file = join(ctx.pacerHome, "app", "sessions.json");
  const count = () => existsSync(file) ? (JSON.parse(readFileSync(file, "utf8")) as unknown[]).length : 0;
  const before = count();
  for (let i = 0; i < 3; i++) await set(ctx, "c", ["--status", "draft"], true).catch(() => undefined);
  await set(ctx, "c", ["--status", "ready", "--override-findings"], true);
  expect(count()).toBe(before);
});
