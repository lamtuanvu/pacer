import { expect, test } from "bun:test";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { childEnv } from "./child-env";
import { fakeCtx } from "./helpers";
import { createTask, taskDatabase, updateTask } from "../src/tasks/store";
import { defaultPumpDeps, pumpOnce, taskData, type PumpDeps } from "../src/link/pump";
import { defaultLedgerApi } from "../src/link/ledger";
import { agentSessionsRevision } from "../src/session/agents-state";
import { writeJsonAtomic } from "../src/fsutil";
import { loopEffectsBridge } from "../src/api/loop-effects-bridge";
import type { Status } from "../src/engine/status";
import type { Ctx } from "../src/types";

const front = process.env.PACER_TEST_FRONT_DOOR;
const core = JSON.stringify([process.execPath, join(import.meta.dir, "../src/cli.ts")]);
const EMPTY_REVISION = "4f53cda18c2baa0c0354bb5f9a3ecbe5ed12ab4d8e11ba873c2f11161202b945";

function statusFixture(ctx: Ctx, overrides: Record<string, unknown> = {}): Status {
  return {
    generatedAt: ctx.now,
    strategy: "test",
    planner: "planner",
    mode: "normal",
    disabled: false,
    paused: null,
    modeHold: null,
    calendarPace: true,
    providers: [],
    executors: { ranked: [], excluded: [] },
    ...overrides,
  } as unknown as Status;
}

interface Options {
  status?: Record<string, unknown>;
  statusError?: string;
  agentRevision?: boolean;
  seedLedger?: boolean;
  seedData?: (id: string, record: Record<string, unknown>) => Record<string, unknown>;
  files?: Record<string, unknown>;
  cases?: number;
  effects?: { attention?: unknown[]; orcaHandles?: string[]; hostProbe?: boolean };
}

function file(path: string): unknown {
  if (!existsSync(path)) return null;
  try { return JSON.parse(readFileSync(path, "utf8")); } catch { return readFileSync(path, "utf8"); }
}

async function parity(name: string, mutate: (ctx: Ctx, ids: string[]) => void, options: Options = {}) {
  if (!front) return;
  const base = fakeCtx({ which: () => null });
  const ids: string[] = [];
  for (let i = 0; i < (options.cases ?? 1); i++) {
    const task = createTask(base, {
      brief: { goal: `${name} ${i}`, repo: base.home },
      kind: null,
      requestedExecutor: null,
      timeoutS: 60,
    });
    ids.push(task.id);
  }
  mutate(base, ids);
  const tsStatus = statusFixture(base, options.status ?? {});
  const root = mkdtempSync(join(tmpdir(), "pacer-pump-parity-"));
  const tsHome = join(root, "ts"), rsHome = join(root, "rs");
  cpSync(base.home, tsHome, { recursive: true });
  cpSync(base.home, rsHome, { recursive: true });

  const seed = (ctx: Ctx) => {
    mkdirSync(join(ctx.pacerHome, "link"), { recursive: true });
    mkdirSync(join(ctx.pacerHome, "state"), { recursive: true });
    const head = taskDatabase(ctx).query<{ head: number | null }, []>("SELECT MAX(seq) AS head FROM task_changes").get()?.head ?? 0;
    if (options.seedLedger !== false) {
      const rows = ids.map(id => {
        const raw = taskDatabase(ctx).query<{ record: string }, [string]>("SELECT record FROM tasks WHERE id=?").get(id)!.record;
        const record = JSON.parse(raw) as Record<string, unknown>;
        const seeded = options.seedData ? options.seedData(id, record) : record;
        return {
          id,
          state: (seeded.state as string) ?? "queued",
          data: taskData(seeded as never),
        };
      });
      defaultLedgerApi.writeLedger(ctx, rows);
      defaultLedgerApi.writeCursor(ctx, head);
      // Rust mirrors the cursor and the published task data in shared files.
      writeJsonAtomic(join(ctx.pacerHome, "state/pump-cursor.json"), head);
      writeJsonAtomic(join(ctx.pacerHome, "link/task-data-seen.json"), Object.fromEntries(rows.map(r => [r.id, r.data])));
      writeJsonAtomic(join(ctx.pacerHome, "link/task-states.json"), Object.fromEntries(rows.map(r => [r.id, r.state])));
      writeJsonAtomic(join(ctx.pacerHome, "link/task-events-at.json"), Object.fromEntries(rows.map(r => [r.id, ctx.now])));
    }
    if (options.agentRevision) writeJsonAtomic(join(ctx.pacerHome, "link/agent-sessions-seen.json"), "old-revision");
    for (const [path, value] of Object.entries(options.files ?? {})) {
      writeJsonAtomic(join(ctx.pacerHome, path), value);
    }
  };
  const tsCtx: Ctx = { ...base, home: tsHome, pacerHome: join(tsHome, ".pacer") };
  const rsCtx: Ctx = { ...base, home: rsHome, pacerHome: join(rsHome, ".pacer") };
  seed(tsCtx);
  seed(rsCtx);
  const tsRevision = agentSessionsRevision(tsCtx);
  const TOKEN = "pump-effects-token";
  let server: ReturnType<typeof Bun.serve> | undefined;
  const effectsRecorder = join(rsHome, "effects.txt");

  try {
    const deps: PumpDeps = {
      ...defaultPumpDeps,
      status: options.statusError ? async () => { throw new Error(options.statusError); } : async () => tsStatus,
      backfillRepos: async () => {},
      probeHosts: async () => [],
      setup: async () => ({ checkedAt: base.now, complete: true, ready: false, items: [] }),
    };
    await pumpOnce(tsCtx, deps, { poll: true });

    const env: Record<string, string> = {
      ...childEnv(rsHome),
      PACER_CORE_ARGV: core,
      PACER_NO_UPDATE_CHECK: "1",
      PACER_NO_SELF_REPAIR: "1",
      PACER_DISCOVERY: "off",
      PACER_DEBUG_NATIVE: "1",
      PACER_TEST_NOW: String(base.now),
      PACER_TEST_STATUS: JSON.stringify(tsStatus),
      PACER_TEST_AGENT_REVISION: options.agentRevision ? tsRevision : EMPTY_REVISION,
    };
    if (options.statusError) {
      env.PACER_TEST_STATUS_ERROR = options.statusError;
      delete env.PACER_TEST_STATUS;
    }
    if (options.effects) {
      writeJsonAtomic(join(rsCtx.pacerHome, "state/test-attention.json"), options.effects.attention ?? []);
      if (options.effects.orcaHandles) env.PACER_TEST_ORCA_HANDLES = options.effects.orcaHandles.join(",");
      if (options.effects.hostProbe) writeJsonAtomic(join(rsCtx.pacerHome, "state/host-probe-at.json"), base.now - 301);
      env.PACER_TEST_EFFECTS_RECORDER = effectsRecorder;
      server = Bun.serve({
        port: 0,
        fetch: async request => {
          if (request.headers.get("authorization") !== `Bearer ${TOKEN}`) return new Response("forbidden", { status: 403 });
          const body = await request.json() as { request: unknown };
          try {
            return Response.json({ result: await loopEffectsBridge(rsCtx, body.request) });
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
    expect(code, `${stdout}\n${stderr}`).toBe(0);
    if (options.effects) {
      const kinds = existsSync(effectsRecorder)
        ? readFileSync(effectsRecorder, "utf8").trim().split("\n").filter(Boolean)
        : [];
      expect(kinds).toContain("pump.notify");
      if (options.effects.hostProbe) expect(kinds).toContain("pump.host-probes");
      if (options.effects.orcaHandles) expect(kinds).toContain("pump.orca-terminals");
    }

    const scrub = (value: unknown): unknown => {
      if (typeof value === "string") return value.split(tsHome).join("<HOME>").split(rsHome).join("<HOME>");
      if (Array.isArray(value)) return value.map(scrub);
      if (value && typeof value === "object") {
        const object = value as Record<string, unknown>;
        if (object.kind === "activity" && typeof object.id === "string") {
          const { id: _id, ...rest } = object;
          return Object.fromEntries(Object.entries(rest).map(([key, item]) => [key, scrub(item)]));
        }
        if (typeof object.kind === "string" && typeof object.text === "string" && "at" in object) {
          // Activity ids are random per process; the repo key depends on the
          // fixture's absolute path. Both are presentation metadata here.
          const { id: _id, repo: _repo, ...rest } = object;
          return Object.fromEntries(Object.entries(rest).map(([key, item]) => [key, scrub(item)]));
        }
        return Object.fromEntries(Object.entries(object).map(([key, item]) => [key, scrub(item)]));
      }
      return value;
    };
    const outbox = (ctx: Ctx) => {
      const path = join(ctx.pacerHome, "link/outbox.jsonl");
      if (!existsSync(path)) return [];
      return readFileSync(path, "utf8").split("\n").filter(Boolean).map(line => {
        const { seq: _seq, at: _at, ...rest } = JSON.parse(line) as Record<string, unknown>;
        return scrub(rest);
      });
    };
    expect(outbox(rsCtx), `${stdout}\n${stderr}`).toEqual(outbox(tsCtx));
    for (const path of [
      "link/latest.json",
      "state/activity.jsonl",
      "state/activity-status.json",
      "state/pause.json",
      "state/mode-hold-ended.json",
      "link/agent-sessions-seen.json",
    ]) {
      const ts = file(join(tsCtx.pacerHome, path));
      const rs = file(join(rsCtx.pacerHome, path));
      if (path.endsWith("activity.jsonl")) {
        const lines = (home: string) => {
          const full = join(home, path);
          if (!existsSync(full)) return [] as unknown[];
          return readFileSync(full, "utf8").split("\n").filter(Boolean).map(line => scrub(JSON.parse(line)));
        };
        expect(lines(rsCtx.pacerHome)).toEqual(lines(tsCtx.pacerHome));
      } else if (path === "link/latest.json" && ts && rs) {
        const strip = (v: unknown) => {
          const { seq: _seq, at: _at, ...rest } = v as Record<string, unknown>;
          return scrub(rest);
        };
        expect(strip(rs)).toEqual(strip(ts));
      } else {
        expect(rs, path).toEqual(ts);
      }
    }
  } finally {
    server?.stop(true);
    rmSync(root, { recursive: true, force: true });
  }
}

test.skipIf(!front)("a quiet poll with a seeded cursor publishes nothing", async () => {
  await parity("quiet", (ctx, ids) => {
    updateTask(ctx, ids[0]!, task => { task.state = "done"; task.resolved = "reviewed"; });
  });
});

test.skipIf(!front)("a running-to-done change publishes one task entity", async () => {
  await parity("state-change", (ctx, ids) => {
    updateTask(ctx, ids[0]!, task => { task.state = "running"; task.executor = "planner"; });
    updateTask(ctx, ids[0]!, task => {
      task.state = "done";
      task.result = { status: "done", executor: "planner", model: null, files: "", report: "ok", backend: "direct" } as never;
    });
  }, {
    seedData: (_id, record) => ({ ...record, state: "running", executor: "planner", result: undefined }),
  });
});

test.skipIf(!front)("an expired pause is removed and published", async () => {
  await parity("pause-expiry", () => {}, { files: { "state/pause.json": { until: 0, reason: null, by: null } } });
});

test.skipIf(!front)("a stricter mode publishes a mode event and an alert", async () => {
  await parity("mode-change", () => {}, { status: { mode: "strict" } });
});

test.skipIf(!front)("an ended mode hold appends activity and a marker", async () => {
  await parity("mode-hold", () => {}, { files: { "state/mode-hold.json": { mode: "strict", until: 0 } } });
});

test.skipIf(!front)("a failing status publishes one status-error alert", async () => {
  await parity("status-error", () => {}, { statusError: "x" });
});

test.skipIf(!front)("a changed agent-sessions revision publishes a config event", async () => {
  await parity("agent-revision", () => {}, { agentRevision: true });
});

test.skipIf(!front)("a null cursor reconciles every task once", async () => {
  await parity("reconcile", () => {}, { cases: 2, seedLedger: false });
});

test.skipIf(!front)("notification, host probe and Orca steps go through Core effects", async () => {
  await parity("effects", () => {}, {
    effects: { attention: [], orcaHandles: ["terminal-fixture"], hostProbe: true },
  });
});
