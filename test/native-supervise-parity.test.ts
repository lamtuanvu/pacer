import { expect, test } from "bun:test";
import { appendFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { childEnv } from "./child-env";
import { fakeCtx } from "./helpers";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { superviseTasks } from "../src/tasks/api";
import type { Ctx } from "../src/types";

const front = process.env.PACER_TEST_FRONT_DOOR;
const core = JSON.stringify([process.execPath, join(import.meta.dir, "../src/cli.ts")]);

type Mutate = (ctx: Ctx, id: string) => void;

/** A live run wrapper whose command line names `run.sh` (readRunLiveness). */
function liveRun(home: string, ctx: Ctx, id: string, extra: Record<string, unknown> = {}) {
  const dir = join(home, "runs", id);
  mkdirSync(dir, { recursive: true });
  const script = join(dir, "run.sh");
  writeFileSync(script, "#!/bin/sh\nsleep 60\n", { mode: 0o755 });
  const proc = Bun.spawn(["sh", script], { stdout: "ignore", stderr: "ignore" });
  writeFileSync(join(dir, "pid"), String(proc.pid));
  updateTask(ctx, id, task => {
    task.state = "running";
    task.run = {
      dir, attempt: 1, executor: "pacer-exec-direct", startedAt: ctx.now - 100,
      logFile: join(dir, "runner.log"), ...extra,
    } as never;
    task.runnerPid = 999_999;
  });
  return proc;
}

async function parity(name: string, mutate: Mutate, options: { live?: boolean; recorder?: boolean } = {}) {
  if (!front) return;
  const base = fakeCtx();
  const task = createTask(base, {
    brief: { goal: name, repo: base.home }, kind: "task", requestedExecutor: "pacer-exec-direct", timeoutS: 60,
  });
  mutate(base, task.id);
  const root = mkdtempSync(join(tmpdir(), "pacer-supervise-parity-"));
  const tsHome = join(root, "ts"), rsHome = join(root, "rs");
  cpSync(base.home, tsHome, { recursive: true });
  cpSync(base.home, rsHome, { recursive: true });
  const wrappers: { kill(): void }[] = [];
  try {
    const tsCtx: Ctx = { ...base, home: tsHome, pacerHome: join(tsHome, ".pacer") };
    const rsCtx: Ctx = { ...base, home: rsHome, pacerHome: join(rsHome, ".pacer") };
    if (options.live) {
      wrappers.push(liveRun(tsHome, tsCtx, task.id));
      wrappers.push(liveRun(rsHome, rsCtx, task.id));
    }
    const recorderA = join(tsHome, "spawn.txt"), recorderB = join(rsHome, "spawn.txt");
    const spawn = (_ctx: Ctx, id: string) => {
      appendFileSync(recorderA, `${id}\n`);
      return 4242;
    };
    await superviseTasks(tsCtx, spawn as never);

    const child = Bun.spawn([front, "_service-tick", "supervise"], {
      env: {
        ...childEnv(rsHome), HOME: rsHome, PACER_HOME: join(rsHome, ".pacer"), PACER_CORE_ARGV: core,
        PACER_NO_UPDATE_CHECK: "1", PACER_NO_SELF_REPAIR: "1", PACER_DISCOVERY: "off",
        PACER_DEBUG_NATIVE: "1", PACER_TEST_NOW: String(base.now),
        PACER_TEST_SPAWN_RECORDER: recorderB,
      },
      stdout: "pipe", stderr: "pipe",
    });
    const [stdout, stderr] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text()]);
    const code = await child.exited;
    expect(code, `${stdout}\n${stderr}`).toBe(0);

    const scrubPaths = (value: unknown): unknown => {
      if (typeof value === "string") return value.split(tsHome).join("<HOME>").split(rsHome).join("<HOME>");
      if (Array.isArray(value)) return value.map(scrubPaths);
      if (value && typeof value === "object") {
        return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, scrubPaths(item)]));
      }
      return value;
    };
    const normalize = (record: Record<string, unknown>) => {
      const { updatedAt: _updatedAt, rev: _rev, ...rest } = record as Record<string, unknown>;
      return scrubPaths(rest);
    };
    const tsTask = readTask(tsCtx, task.id);
    const rsTask = readTask(rsCtx, task.id);
    expect(tsTask).not.toBeNull();
    expect(rsTask).not.toBeNull();
    expect(normalize(rsTask as unknown as Record<string, unknown>)).toEqual(normalize(tsTask as unknown as Record<string, unknown>));
    if (options.recorder) {
      const spawned = (path: string) => existsSync(path) ? readFileSync(path, "utf8").trim() : "";
      expect(spawned(recorderB)).toBe(spawned(recorderA));
    }
  } finally {
    for (const wrapper of wrappers) wrapper.kill();
    rmSync(root, { recursive: true, force: true });
  }
}

test.skipIf(!front)("never started runner fails with the same report", async () => {
  await parity("never-started", (ctx, id) => {
    updateTask(ctx, id, task => { task.createdAt = ctx.now - 700; });
  });
});

test.skipIf(!front)("a runner that exited fails with the same report", async () => {
  await parity("runner-exited", (ctx, id) => {
    updateTask(ctx, id, task => {
      task.state = "running";
      task.attempts = [{ executor: "pacer-exec-direct", model: null, startedAt: ctx.now - 200, endedAt: ctx.now - 100, exitCode: 1, timedOut: false, limitHit: false, log: "runner.log" }] as never;
      task.runnerPid = 999_999;
    });
  });
});

test.skipIf(!front)("a pre-launch stop settles before an executor ran", async () => {
  await parity("pre-launch-stop", (ctx, id) => {
    updateTask(ctx, id, task => {
      task.state = "running";
      task.executorProvider = "pacer-exec-direct";
      task.stopPending = { reason: "user", requestedAt: ctx.now, attempt: 1 } as never;
      task.runnerPid = 999_999;
    });
  });
});

test.skipIf(!front)("a remote run is untouched", async () => {
  await parity("remote-run", (ctx, id) => {
    updateTask(ctx, id, task => {
      task.state = "running";
      task.run = { host: "box", dir: "/tmp/remote", attempt: 1 } as never;
    });
  });
});

test.skipIf(!front)("a dead runner with a live run is relaunched once", async () => {
  await parity("relaunch", () => {}, { live: true, recorder: true });
});

test.skipIf(!front)("a recent relaunch is throttled", async () => {
  await parity("throttled", (ctx, id) => {
    updateTask(ctx, id, task => { task.resumeSpawnedAt = ctx.now - 30; });
  }, { live: true, recorder: true });
});

test.skipIf(!front)("a stopped handover without a live run is settled", async () => {
  await parity("handover-settle", (ctx, id) => {
    updateTask(ctx, id, task => {
      task.state = "stopped";
      task.handover = { state: "handed-over" } as never;
      task.run = {
        dir: join(ctx.home, "runs", id), attempt: 1, executor: "pacer-exec-direct",
        startedAt: ctx.now - 100, logFile: "runner.log",
      } as never;
      task.runnerPid = 999_999;
    });
  });
});

test.skipIf(!front)("a stopped handover with a live run gets one replacement", async () => {
  await parity("handover-relaunch", (ctx, id) => {
    updateTask(ctx, id, task => {
      task.state = "stopped";
      task.handover = { state: "handed-over" } as never;
      task.runnerPid = 999_999;
    });
  }, { live: true, recorder: true });
});
