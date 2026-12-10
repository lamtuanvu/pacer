import { expect, test } from "bun:test";
import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import type { ProjectState } from "../src/canvas/scan";
import { shutdownPlugins } from "../src/plugins";
import { startServer } from "../src/serve/http";
import { tmpDir } from "./helpers";
import { checkHome, enableChecker, installChecker } from "./fixtures/canvas-check-plugins";

test("a running service checks an open project by itself and reports the findings over the operation", async () => {
  const ctx = checkHome();
  installChecker(ctx, "fx-check-a");
  await enableChecker(ctx, "fx-check-a");
  const root = join(realpathSync(tmpDir()), "design", "app");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", kind: "fx-kind", boards: [{ id: "a", file: "a.html", title: "A", x: 0, y: 0, w: 400, h: 300, status: "draft" }] }));
  writeFileSync(join(root, "a.html"), "FAIL");
  const { project } = await callOp(ctx, "canvas.project.open", { path: root }, { participant: "human" }) as ProjectState;
  const server = startServer(() => ({ ...ctx, now: Date.now() / 1000 }), { port: 0, pumpMs: 0 });
  try {
    const ask = async () => {
      const res = await fetch(`http://127.0.0.1:${server.port}/v3/ops/canvas.finding.list`, {
        method: "POST", body: JSON.stringify({ id: project.id }), headers: { authorization: `Bearer ${server.token}`, "content-type": "application/json" },
      });
      return (await res.json() as { result: { findings: { plugin: string; severity: string }[] } }).result.findings;
    };
    let found: Awaited<ReturnType<typeof ask>> = [];
    for (let i = 0; i < 100 && !found.some(f => f.plugin === "fx-check-a"); i++) { await Bun.sleep(100); found = await ask(); }
    expect(found.some(f => f.plugin === "fx-check-a" && f.severity === "block")).toBe(true);
    expect(found.some(f => f.plugin === "pacer")).toBe(true);
  } finally { server.stop(); await shutdownPlugins(ctx); }
}, 30_000);

test("the check scheduler creates no canvas table, and takes no write lock, in a home that never used the canvas", async () => {
  const ctx = checkHome();
  const { taskDatabase } = await import("../src/tasks/store");
  const { startCanvasChecks } = await import("../src/canvas/check-schedule");
  const db = taskDatabase(ctx);
  const tables = () => db.query<{ name: string }, []>("SELECT name FROM sqlite_master WHERE name LIKE 'canvas_%'").all();
  const before = tables();
  // A writer holds the store: a scheduler pass that took a write lock would wait on it, and stall this thread for the busy timeout.
  const writer = new (await import("bun:sqlite")).Database(join(ctx.pacerHome, "state/tasks.db"));
  writer.exec("BEGIN IMMEDIATE");
  const scheduler = startCanvasChecks(() => ctx, { pollMs: 20 });
  try {
    const started = performance.now();
    await Bun.sleep(150);
    expect(performance.now() - started).toBeLessThan(1000);
    expect(tables()).toEqual(before);
  } finally { scheduler.stop(); writer.exec("ROLLBACK"); writer.close(); }
});

test("the pages-seen memory forgets a project nobody has looked at for longer than the longest retry wait", async () => {
  const { checkProject, pagesSeenCount, RETRY_MAX_S } = await import("../src/canvas/check-schedule");
  const ctx = checkHome();
  installChecker(ctx, "fx-check-p");
  await enableChecker(ctx, "fx-check-p");
  const open = async (name: string) => {
    const root = join(realpathSync(tmpDir()), "design", name);
    mkdirSync(root, { recursive: true });
    writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name, kind: "fx-kind", boards: [{ id: "a", file: "a.html", title: "A", x: 0, y: 0, w: 400, h: 300, status: "draft" }] }));
    writeFileSync(join(root, "a.html"), "ok");
    return ((await callOp(ctx, "canvas.project.open", { path: root }, { participant: "human" })) as ProjectState).project.id;
  };
  try {
    const one = await open("one"), two = await open("two");
    let t = 5_000_000;
    const at = { ...ctx, clock: () => t } as typeof ctx;
    const base = pagesSeenCount();
    await checkProject(at, one);
    await checkProject(at, two);
    expect(pagesSeenCount()).toBe(base + 2);
    t += RETRY_MAX_S + 1;
    await checkProject(at, two);
    expect(pagesSeenCount()).toBe(base + 1);
  } finally { await shutdownPlugins(ctx); }
}, 30_000);
