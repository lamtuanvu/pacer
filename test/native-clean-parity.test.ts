import { expect, test } from "bun:test";
import { cpSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { childEnv } from "./child-env";
import { fakeCtx, realRun } from "./helpers";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { autoCleanTask } from "../src/tasks/cleanup";
import type { Ctx } from "../src/types";

const front = process.env.PACER_TEST_FRONT_DOOR;
const CLI = [process.execPath, join(import.meta.dir, "../src/cli.ts")];

async function tick(ctx: Ctx, home: string) {
  const child = Bun.spawn([front!, "_service-tick", "sweep"], {
    env: {
      ...childEnv(home), HOME: home, PACER_HOME: ctx.pacerHome,
      PACER_CORE_ARGV: JSON.stringify(CLI), PACER_NO_UPDATE_CHECK: "1",
      PACER_NO_SELF_REPAIR: "1", PACER_DISCOVERY: "off", PACER_DEBUG_NATIVE: "1",
      PACER_TEST_NOW: String(ctx.now),
    },
    stdout: "pipe", stderr: "pipe",
  });
  const [stdout, stderr] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text()]);
  expect(await child.exited, `${stdout}\n${stderr}`).toBe(0);
}

function fixture(autoClean: boolean) {
  const base = fakeCtx();
  const task = createTask(base, {
    brief: { goal: "clean parity", repo: base.home }, kind: "task", requestedExecutor: "pacer-exec-direct", timeoutS: 60,
  });
  updateTask(base, task.id, t => {
    t.state = "done";
    t.review = { accepted: true, at: base.now } as never;
    t.run = { mode: "new", workdir: join(base.pacerHome, "worktrees/tag", task.id), executor: "pacer-exec-direct", attempt: 1, startedAt: base.now - 20, logFile: "log" } as never;
  });
  writeFileSync(join(base.pacerHome, "strategy.yaml"), `planner: claude-code\nproviders: {claude-code: {}, codex: {}}\nexecution: {auto_clean: ${autoClean}}\n`);
  return { base, task };
}

async function parity(autoClean: boolean, setup?: (home: string, ctx: Ctx, id: string) => void) {
  const { base, task } = fixture(autoClean);
  const root = mkdtempSync(join(tmpdir(), "pacer-clean-parity-"));
  try {
    const tsHome = join(root, "ts"), rsHome = join(root, "rs");
    cpSync(base.home, tsHome, { recursive: true });
    cpSync(base.home, rsHome, { recursive: true });
    const tsCtx: Ctx = { ...base, home: tsHome, pacerHome: join(tsHome, ".pacer"), run: realRun };
    const rsCtx: Ctx = { ...base, home: rsHome, pacerHome: join(rsHome, ".pacer"), run: realRun };
    for (const [home, ctx] of [[tsHome, tsCtx], [rsHome, rsCtx]] as const) {
      const workdir = join(ctx.pacerHome, "worktrees/tag", task.id);
      const repo = join(home, "repo");
      mkdirSync(repo, { recursive: true });
      const git = (...args: string[]) => {
        const r = Bun.spawnSync(["git", ...args], { cwd: repo, stdout: "ignore", stderr: "pipe" });
        if (r.exitCode !== 0) throw new Error(new TextDecoder().decode(r.stderr));
      };
      git("init", "-q");
      git("config", "user.email", "test@example.invalid");
      git("config", "user.name", "Test");
      writeFileSync(join(repo, "README"), "hello");
      git("add", "README");
      git("commit", "-qm", "init");
      mkdirSync(dirname(workdir), { recursive: true });
      git("worktree", "add", "-q", "-b", `pacer/${task.id}`, workdir, "HEAD");
      updateTask(ctx, task.id, t => {
        t.run!.workdir = workdir;
        t.brief.repo = repo;
      });
      setup?.(home, ctx, task.id);
    }
    await autoCleanTask(tsCtx, task.id);
    await tick(rsCtx, rsHome);
    return {
      tsExists: existsSync(join(tsCtx.pacerHome, "worktrees/tag", task.id)),
      rsExists: existsSync(join(rsCtx.pacerHome, "worktrees/tag", task.id)),
      tsTask: readTask(tsCtx, task.id),
      rsTask: readTask(rsCtx, task.id),
    };
  } finally { rmSync(root, { recursive: true, force: true }); }
}

test.skipIf(!front)("a reviewed done task's worktree is removed by both", async () => {
  const result = await parity(true);
  expect(result.rsExists).toBe(result.tsExists);
  expect(result.rsExists).toBe(false);
});

test.skipIf(!front)("execution.auto_clean false leaves the worktree in both", async () => {
  const result = await parity(false);
  expect(result.rsExists).toBe(result.tsExists);
  expect(result.rsExists).toBe(true);
});

test.skipIf(!front)("a worktree directory replaced by a symlink is kept", async () => {
  const result = await parity(true, (home, ctx, id) => {
    const dir = join(ctx.pacerHome, "worktrees/tag", id);
    const outside = join(home, "outside");
    mkdirSync(outside, { recursive: true });
    writeFileSync(join(outside, "keep.txt"), "keep");
    rmSync(dir, { recursive: true, force: true });
    const { symlinkSync } = require("node:fs") as typeof import("node:fs");
    symlinkSync(outside, dir);
  });
  expect(result.rsExists).toBe(true);
  expect(result.tsExists).toBe(true);
});
