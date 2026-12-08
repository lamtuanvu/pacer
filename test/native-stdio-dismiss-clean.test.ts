import { expect, test } from "bun:test";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { childEnv } from "./child-env";
import { gitInfo } from "../src/core/git";
import { createTaskWorktree } from "../src/supervisor/worktree";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { fakeCtx, gitRepo, realRun } from "./helpers";

// `task.dismiss` over `pacer api --stdio` through the native front door must honour
// `execution.auto_clean` exactly as the HTTP door and TypeScript do: dismissal
// cleans a settled task's clean local worktree only when auto-clean is on.
// Needs the native front door: PACER_TEST_FRONT_DOOR=<abs path>/target/debug/pacer.
const front = process.env.PACER_TEST_FRONT_DOOR;
const CLI = [process.execPath, join(import.meta.dir, "../src/cli.ts")];

async function dismissOverStdio(autoClean: boolean) {
  const ctx = fakeCtx({ run: realRun }), repo = gitRepo();
  const task = createTask(ctx, { brief: { goal: "stdio dismiss", repo }, kind: null, requestedExecutor: null, timeoutS: 60 });
  const info = await gitInfo(realRun, repo);
  if ("error" in info) throw new Error(info.error);
  const worktree = await createTaskWorktree(ctx, info, task.id, "main");
  if ("error" in worktree) throw new Error(worktree.error);
  const runDir = join(ctx.pacerHome, "runs", task.id, "1");
  mkdirSync(runDir, { recursive: true });
  updateTask(ctx, task.id, t => {
    t.state = "done";
    t.worktree = worktree.workdir;
    t.run = { dir: runDir, attempt: 1, executor: "codex", startedAt: 1, mode: "new", workdir: worktree.workdir, logFile: "" } as never;
  });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), `planner: claude-code\nproviders: {claude-code: {}, codex: {}}\nexecution: {auto_clean: ${autoClean}}\n`);
  const child = Bun.spawn([front!, "api", "--stdio"], {
    env: {
      ...childEnv(ctx.home), HOME: ctx.home, PACER_HOME: ctx.pacerHome, PACER_CORE_ARGV: JSON.stringify(CLI),
      PACER_NO_UPDATE_CHECK: "1", PACER_NO_SELF_REPAIR: "1", PACER_DISCOVERY: "off", PACER_DEBUG_NATIVE: "1",
    },
    stdin: "pipe", stdout: "pipe", stderr: "pipe",
  });
  try {
    const lines = [
      { jsonrpc: "2.0", id: 1, method: "hello", params: { protocol: 3 } },
      { jsonrpc: "2.0", id: 2, method: "task.dismiss", params: { ids: [task.id] } },
    ].map(line => JSON.stringify(line));
    await child.stdin.write(lines.join("\n") + "\n");
    await child.stdin.end();
    const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    expect(code, stderr).toBe(0);
    const reply = JSON.parse(stdout.trim().split("\n")[1]!);
    expect(reply.result?.dismissed, stdout).toEqual([task.id]);
  } finally { if (child.exitCode === null) { child.kill("SIGTERM"); await child.exited; } }
  expect(readTask(ctx, task.id)?.dismissed).toBe(true);
  return existsSync(worktree.path);
}

test.skipIf(!front)("stdio task.dismiss with execution.auto_clean false keeps a clean local worktree", async () => {
  expect(await dismissOverStdio(false)).toBe(true);
}, 60_000);

test.skipIf(!front)("stdio task.dismiss with execution.auto_clean true removes it", async () => {
  expect(await dismissOverStdio(true)).toBe(false);
}, 60_000);
