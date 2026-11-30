import { expect, test } from "bun:test";
import { Database } from "bun:sqlite";
import { cpSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { childEnv } from "./child-env";
import { fakeCtx } from "./helpers";
import { createTask, taskDatabase, updateTask } from "../src/tasks/store";
import { maintainTaskHistory } from "../src/tasks/history";
import { pruneTaskChanges } from "../src/tasks/changes";
import type { Ctx } from "../src/types";

const front = process.env.PACER_TEST_FRONT_DOOR;

function tables(ctx: Ctx) {
  const db = new Database(join(ctx.pacerHome, "state/tasks.db"));
  try {
    return {
      settled: db.query("SELECT task_id,at FROM task_first_settle ORDER BY task_id,at").all(),
      attempts: db.query("SELECT task_id,attempt,coverage,input,output,total FROM attempt_usage ORDER BY task_id,attempt").all(),
      changes: (db.query("SELECT count(*) AS n FROM task_changes").get() as { n: number }).n,
    };
  } finally { db.close(); }
}

test.skipIf(!front)("first-settle and attempt usage backfill match TypeScript", async () => {
  const base = fakeCtx();
  const task = createTask(base, {
    brief: { goal: "history parity", repo: base.home }, kind: "task", requestedExecutor: null, timeoutS: 60,
  });
  updateTask(base, task.id, t => {
    t.state = "done";
    t.settledAt = 1000;
    t.attempts = [{
      executor: "pacer-exec-direct", model: "m", startedAt: 900, endedAt: 1000, exitCode: 0, timedOut: false, limitHit: false,
      tokens: { coverage: "measured", input: 10, output: 5, total: 15, cacheRead: 0, cacheWrite: 0, reasoning: 0, turns: 1,
        source: "fixture", selfReported: false, extractor: "fixture@1", capturedAt: 1000 },
    }] as never;
  });
  const root = mkdtempSync(join(tmpdir(), "pacer-history-parity-"));
  try {
    const tsHome = join(root, "ts"), rsHome = join(root, "rs");
    cpSync(base.home, tsHome, { recursive: true });
    cpSync(base.home, rsHome, { recursive: true });
    const tsCtx: Ctx = { ...base, home: tsHome, pacerHome: join(tsHome, ".pacer") };
    const rsCtx: Ctx = { ...base, home: rsHome, pacerHome: join(rsHome, ".pacer") };
    await maintainTaskHistory(tsCtx);

    const child = Bun.spawn([front!, "_service-tick", "history"], {
      env: {
        ...childEnv(rsHome), HOME: rsHome, PACER_HOME: rsCtx.pacerHome,
        PACER_CORE_ARGV: JSON.stringify([process.execPath, join(import.meta.dir, "../src/cli.ts")]),
        PACER_NO_UPDATE_CHECK: "1", PACER_NO_SELF_REPAIR: "1", PACER_DISCOVERY: "off",
        PACER_DEBUG_NATIVE: "1", PACER_TEST_NOW: String(base.now),
      },
      stdout: "pipe", stderr: "pipe",
    });
    const [stdout, stderr] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text()]);
    expect(await child.exited, `${stdout}\n${stderr}`).toBe(0);
    expect(tables(rsCtx)).toEqual(tables(tsCtx));
  } finally { rmSync(root, { recursive: true, force: true }); }
});

test("task changes are bounded by age and row count", () => {
  const ctx = fakeCtx();
  const db = taskDatabase(ctx);
  const cutoff = ctx.now - 8 * 86400;
  for (let i = 0; i < 3; i++) {
    db.query("INSERT INTO task_changes(task_id,rev,state,at) VALUES(?,?,?,?)").run(`old-${i}`, 1, "done", cutoff);
  }
  db.query("INSERT INTO task_changes(task_id,rev,state,at) VALUES(?,?,?,?)").run("fresh", 1, "done", ctx.now);
  expect(pruneTaskChanges(ctx)).toBe(3);
  db.close();
});
