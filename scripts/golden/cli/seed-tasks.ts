/**
 * Seed the fixed-timestamp task home used by the native CLI goldens.
 *
 * Run from the repository root: `bun scripts/golden/cli/seed-tasks.ts`.
 * The generated ids are written to `ids.json` beside the records so the golden
 * cases can address them and normalize them to stable placeholders.
 */
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { makeCtx } from "../../../src/ctx";
import { createTask, taskDatabase, updateTask } from "../../../src/tasks/store";
import type { TaskRecord } from "../../../src/tasks/types";

const root = resolve(import.meta.dir, "..", "..", "..");
const target = join(root, "crates", "cli", "tests", "golden", "homes", "tasks");
const NOW = 1_800_000_000;

type Role = "queued" | "running" | "done" | "reviewed" | "failed" | "needs_input" | "archived";

const sandbox = mkdtempSync(join(tmpdir(), "pacer-seed-tasks-"));
try {
  const home = join(sandbox, "home");
  const user = join(sandbox, "user");
  mkdirSync(home, { recursive: true });
  mkdirSync(user, { recursive: true });
  // Start from the shared basic fixture so strategy and token resolve the same way.
  cpSync(join(root, "crates", "cli", "tests", "golden", "homes", "basic"), home, { recursive: true });
  const ctx = makeCtx({ home: user, pacerHome: home, env: { HOME: user, PACER_HOME: home }, now: NOW });

  const ids = {} as Record<Role, string>;
  const make = (role: Role) => {
    const task = createTask(ctx, {
      brief: { goal: `${role} goal`, repo: ".", scope: "cli" },
      kind: "feature",
      requestedExecutor: "codex",
      timeoutS: 1800,
      title: `${role} title`,
    });
    ids[role] = task.id;
    return task;
  };

  const queued = make("queued");
  void queued;

  const running = make("running");
  updateTask(ctx, running.id, (t: TaskRecord) => {
    t.state = "running";
    t.executor = "codex";
    t.pendingAttempt = { routing: { chosen: "codex", reason: "seeded", skipped: [], kind: null, kindSource: "brief", rule: "seed", why: "seed" }, usageAtStart: { account: "codex", usedPct: 12, window: "5h", at: NOW }, tier: "standard" } as never;
    t.attemptStartedAt = NOW - 60;
    t.live = { backend: "local", worker: "worker", terminal: "terminal", executor: "codex", agent: "codex", since: NOW - 60 };
  });

  const done = make("done");
  updateTask(ctx, done.id, (t: TaskRecord) => {
    t.state = "done";
    t.executor = "codex";
    t.settledAt = NOW - 120;
    t.result = {
      executor: "codex", model: "gpt-5", exitCode: 0, files: "src/a.ts\nsrc/b.ts",
      report: "done report", acceptance: { cmd: "bun test", passed: true, exitCode: 0, shell: "bun" },
    } as never;
  });

  const reviewed = make("reviewed");
  updateTask(ctx, reviewed.id, (t: TaskRecord) => {
    t.state = "done";
    t.executor = "codex";
    t.settledAt = NOW - 180;
    t.review = { accepted: true, kind: "feature", note: "ok", at: NOW - 170 };
    t.resolved = "reviewed";
    t.result = { executor: "codex", model: "gpt-5", exitCode: 0, files: "", report: "reviewed report", acceptance: { cmd: "true", passed: true } } as never;
  });

  const failed = make("failed");
  updateTask(ctx, failed.id, (t: TaskRecord) => {
    t.state = "failed";
    t.executor = "codex";
    t.settledAt = NOW - 240;
    t.result = { executor: "codex", model: "gpt-5", exitCode: 1, files: "", report: "failed report" } as never;
  });

  const needs = make("needs_input");
  updateTask(ctx, needs.id, (t: TaskRecord) => {
    t.state = "needs_input";
    t.executor = "codex";
    t.question = { text: "Which path?", at: NOW - 300 };
  });

  const archived = make("archived");
  mkdirSync(join(home, "archive", new Date(NOW * 1000).toISOString().slice(0, 7), archived.id), { recursive: true });
  updateTask(ctx, archived.id, (t: TaskRecord) => {
    t.state = "done";
    t.settledAt = NOW - 360;
    t.review = { accepted: true, kind: "feature", note: null, at: NOW - 350 };
    t.resolved = "reviewed";
    t.archived = true;
    t.archivePath = `${home}/archive/2026-01/${archived.id}`;
    t.result = { executor: "codex", exitCode: 0, files: "", report: "archived report" } as never;
  });

  // Flush the WAL so the committed fixture is a self-contained database.
  taskDatabase(ctx).exec("PRAGMA wal_checkpoint(TRUNCATE)");

  // The compatibility JSON files carry the archivePath above; make it portable.
  writeFileSync(
    join(home, "ids.json"),
    `${JSON.stringify({ now: NOW, ids }, null, 2)}\n`,
  );

  rmSync(target, { recursive: true, force: true });
  mkdirSync(target, { recursive: true });
  cpSync(home, target, { recursive: true });
  // The main database is fully checkpointed; a stale WAL would make the fixture
  // non-deterministic across machines.
  for (const suffix of ["-wal", "-shm"]) {
    rmSync(join(target, "state", `tasks.db${suffix}`), { force: true });
  }
  process.stdout.write(`Seeded ${Object.keys(ids).length} tasks into ${target}\n`);
} finally {
  rmSync(sandbox, { recursive: true, force: true });
}
