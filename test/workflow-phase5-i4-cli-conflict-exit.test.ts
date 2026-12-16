import { expect, test } from "bun:test";
import { join } from "node:path";
import { fakeCtx, gitRepo, realRun } from "./helpers";
import {
  getRun, insertRun, insertStep, workflowDatabase,
} from "../src/workflow/store";
import { ensureRunBranch, integrationWorktree } from "../src/workflow/branch";
import { runCmd } from "../src/commands/run";
import { callOp, type OpDeps } from "../src/api/ops";



test("run sync returns non-zero on conflict", async () => {
  const ctx = fakeCtx({ run: realRun, env: { PACER_API: "inprocess" } });
  const repo = gitRepo();
  workflowDatabase(ctx);
  const run = insertRun(ctx, { workflow: "t/feat", version: 1, repo, brief: "b", stepMode: "plain" });
  await ensureRunBranch(ctx, run);
  const live = getRun(ctx, run.id)!;
  const wt = await integrationWorktree(ctx, live);
  // Diverge run branch from main so sync_base conflicts.
  await Bun.write(join(wt, "same.txt"), "run\n");
  await ctx.run(["git", "-C", wt, "add", "."], 10_000);
  await ctx.run(["git", "-C", wt, "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "run"], 10_000);
  await Bun.write(join(repo, "same.txt"), "main\n");
  await ctx.run(["git", "-C", repo, "add", "."], 10_000);
  await ctx.run(["git", "-C", repo, "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "main"], 10_000);

  const deps: OpDeps = {
    delegate: async () => { throw new Error("no delegate"); },
  };
  // Wire callOp path used by runCmd.
  const got = await callOp(ctx, "run.sync_base", { id: run.id, expect_rev: getRun(ctx, run.id)!.rev }, deps);
  const r = got as { ok: boolean; resolution_task?: string };
  expect(r.ok).toBe(false);
  expect(r.resolution_task).toMatch(/^t-/);

  const out = await runCmd(["sync", run.id], ctx, deps);
  expect(out.code).toBe(1);
  expect(out.out).toContain(r.resolution_task!);
});
