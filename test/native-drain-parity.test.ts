import { expect, test } from "bun:test";
import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { childEnv } from "./child-env";
import { fakeCtx, realRun } from "./helpers";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { drainQueue } from "../src/tasks/drain";
import { queueDeps } from "./queue-helpers";
import { validateStrategy } from "../src/config/strategy";
import { loopEffectsBridge } from "../src/api/loop-effects-bridge";
import { beginWorkSync } from "../src/update/desktop/admission";
import { registerWork } from "../src/dispatch/work";
import { setMachineReaders } from "../src/engine/machine";
import type { Ctx } from "../src/types";

const front = process.env.PACER_TEST_FRONT_DOOR;
const core = JSON.stringify([process.execPath, join(import.meta.dir, "../src/cli.ts")]);
const TOKEN = "drain-parity-token";

interface Options {
  strategy?: (base: Record<string, unknown>) => Record<string, unknown>;
  reservation?: boolean;
  effects?: boolean;
  machineGuard?: boolean;
  priority?: [number, number];
  createdAt?: [number, number];
  runningExecutor?: string;
  queuedCount?: number;
}

function strategyFor(options: Options) {
  const base: Record<string, unknown> = {
    planner: "claude-code",
    accounts: { "claude-code": { kind: "claude" }, codex: { kind: "codex" } },
    runners: { codex: { max_tasks: 1 } },
    routing: [{ default: ["codex"] }],
    pacing: { policy: "priority", order: ["codex"] },
  };
  const strategy: Record<string, unknown> = { ...base };
  if (options.machineGuard) {
    // TypeScript derives the guard from execution signals; Rust reads the
    // explicit `execution.machine_guard` (added to its YAML below, since the
    // TypeScript strategy schema rejects the key). Both produce the same queue reason.
    strategy.execution = { local_memory_pressure_limit: "critical" };
  }
  return options.strategy ? options.strategy(base) : strategy;
}

async function parity(name: string, options: Options = {}) {
  if (!front) return;
  if (options.machineGuard) setMachineReaders({ pressure: () => 4 });
  const base = fakeCtx({ which: () => null, run: realRun });
  const strategy = strategyFor(options);
  const queuedCount = options.queuedCount ?? 2;
  const ids: string[] = [];
  const deps = queueDeps(validateStrategy(strategy, "test") as never);
  for (let i = 0; i < queuedCount; i++) {
    const task = createTask(base, {
      brief: { goal: `${name} ${i}`, repo: base.home },
      kind: null,
      requestedExecutor: "codex",
      timeoutS: 60,
    });
    const createdAt = (options.createdAt ?? [base.now - 2, base.now - 1])[i] ?? base.now;
    const priority = (options.priority ?? [0, 5])[i] ?? 0;
    updateTask(base, task.id, t => {
      t.createdAt = createdAt;
      t.queue = { reason: "no_slot", since: createdAt, position: i + 1 };
    });
    // Priority lives in the dispatch work graph; `getWork` reads it from the DB.
    registerWork(base, task.id, { priority, allowDelegation: true });
    ids.push(task.id);
  }
  if (options.runningExecutor) {
    const task = createTask(base, {
      brief: { goal: "already running", repo: base.home },
      kind: null,
      requestedExecutor: options.runningExecutor,
      timeoutS: 60,
    });
    updateTask(base, task.id, t => {
      t.state = "running";
      t.executor = options.runningExecutor;
      t.run = { attempt: 1, executor: options.runningExecutor, dir: join(base.home, "runs", task.id), startedAt: base.now - 10, logFile: "runner.log" } as never;
    });
  }
  if (options.reservation) {
    beginWorkSync(base, { kind: "operation", id: "manual", label: "Manual reservation" });
  }
  const root = mkdtempSync(join(tmpdir(), "pacer-drain-parity-"));
  const tsHome = join(root, "ts"), rsHome = join(root, "rs");
  cpSync(base.home, tsHome, { recursive: true });
  cpSync(base.home, rsHome, { recursive: true });
  const tsCtx: Ctx = { ...base, home: tsHome, pacerHome: join(tsHome, ".pacer") };
  const rsCtx: Ctx = { ...base, home: rsHome, pacerHome: join(rsHome, ".pacer") };
  for (const ctx of [tsCtx, rsCtx]) {
    // Block YAML, as `pacer strategy save` writes it.
    const onDisk = ctx === rsCtx && options.machineGuard
      ? { ...strategy, execution: { ...(strategy.execution as object), machine_guard: { reason: "machine_memory_pressure", detail: "memory pressure critical", machine: { memoryPressure: "critical" } } } }
      : strategy;
    writeFileSync(join(ctx.pacerHome, "strategy.yaml"), Bun.YAML.stringify(onDisk, null, 2));
  }

  let server: ReturnType<typeof Bun.serve> | undefined;
  try {
    const tsSpawned: string[] = [];
    const tsSpawn = (_ctx: Ctx, id: string) => { tsSpawned.push(id); return process.pid; };
    await drainQueue(tsCtx, tsSpawn as never, deps);

    const recorder = join(rsHome, "spawn.txt");
    const effectsRecorder = join(rsHome, "effects.txt");
    const env: Record<string, string> = {
      ...childEnv(rsHome),
      PACER_CORE_ARGV: core,
      PACER_NO_UPDATE_CHECK: "1",
      PACER_NO_SELF_REPAIR: "1",
      PACER_DISCOVERY: "off",
      PACER_DEBUG_NATIVE: "1",
      PACER_TEST_NOW: String(base.now),
      PACER_TEST_SPAWN_RECORDER: recorder,
      PACER_TEST_EFFECTS_RECORDER: effectsRecorder,
    };
    if (options.effects) {
      server = Bun.serve({
        port: 0,
        fetch: async req => {
          if (req.headers.get("authorization") !== `Bearer ${TOKEN}`) return new Response("forbidden", { status: 403 });
          const body = await req.json() as { request: { kind?: string } };
          try {
            // The test Core answers `drain.core` with the same deps used on
            // the TypeScript side, so the spawned sets are comparable.
            const result = (body.request.kind === "drain.core")
              ? { spawned: await drainQueue(rsCtx, ((_ctx: Ctx, id: string) => {
                  writeFileSync(recorder, `${id}\n`, { flag: "a" });
                  return process.pid;
                }) as never, deps) }
              : await loopEffectsBridge(rsCtx, body.request, {
                  spawnRunner: (_ctx: Ctx, id: string) => {
                    writeFileSync(recorder, `${id}\n`, { flag: "a" });
                    return process.pid;
                  },
                });
            return Response.json({ result });
          } catch (error) {
            const e = error as { code?: string; message?: string };
            return Response.json({ error: { code: e.code ?? "internal", message: e.message ?? String(error) } }, { status: 400 });
          }
        },
      });
      env.PACER_TEST_CORE_URL = `http://127.0.0.1:${server.port}/?token=${TOKEN}`;
    }
    const child = Bun.spawn([front, "_service-tick", "pump"], { env, stdout: "pipe", stderr: "pipe" });
    const [stdout, stderr] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text()]);
    const code = await child.exited;
    if (process.env.DEBUG_PARITY) console.log("RS STDERR", stderr, "FILES", { recorder, effectsRecorder });
    expect(code, `${stdout}\n${stderr}`).toBe(0);

    const rsSpawned = existsSync(recorder) ? readFileSync(recorder, "utf8").trim().split("\n").filter(Boolean) : [];
    const effects = existsSync(effectsRecorder) ? readFileSync(effectsRecorder, "utf8").trim().split("\n").filter(Boolean) : [];
    if (options.effects) {
      expect(effects).toContain("drain.core");
    } else {
      expect(effects).not.toContain("drain.core");
    }
    expect(rsSpawned.sort()).toEqual(tsSpawned.sort());
    for (const id of ids) {
      const ts = readTask(tsCtx, id);
      const rs = readTask(rsCtx, id);
      if (options.machineGuard) {
        expect(rs?.state).toBe(ts?.state);
        expect(rs?.queue?.reason?.startsWith("machine_")).toBe(true);
        expect(ts?.queue?.reason?.startsWith("machine_")).toBe(true);
      } else {
        expect({ state: rs?.state, reason: rs?.queue?.reason, executor: rs?.executor })
          .toEqual({ state: ts?.state, reason: ts?.queue?.reason, executor: ts?.executor });
      }
    }
  } finally {
    if (options.machineGuard) setMachineReaders();
    server?.stop(true);
    rmSync(root, { recursive: true, force: true });
  }
}

test.skipIf(!front)("a free slot prefers the higher-priority task", async () => {
  await parity("one-slot", { priority: [0, 5] });
});

test.skipIf(!front)("equal priorities spawn the older task first", async () => {
  await parity("tie-order", { priority: [0, 0], createdAt: [1, 2] });
});

test.skipIf(!front)("a full executor leaves both tasks queued with the same wait", async () => {
  await parity("no-slot", { runningExecutor: "codex" });
});

test.skipIf(!front)("a machine guard holds the queue with the same reason", async () => {
  await parity("machine-guard", { machineGuard: true });
});

test.skipIf(!front)("a held desktop reservation refuses the drain", async () => {
  await parity("reservation", { reservation: true });
});

test.skipIf(!front)("an installed policy plugin routes drain through Core", async () => {
  await parity("policy-plugin", { effects: true, strategy: base => ({
    ...base,
    plugins: { installed: { "policy-fixture": { version: "1.0.0", capabilities: ["policy"] } } },
  }) });
});

test.skipIf(!front)("an enabled classifier routes drain through Core", async () => {
  await parity("classifier", { effects: true, strategy: base => ({
    ...base,
    plugins: { installed: { "pacer-classify": { version: "1.0.0", capabilities: ["classify"] } } },
  }) });
});
