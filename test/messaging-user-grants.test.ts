import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, gitRepo, realRun, tmpDir } from "./helpers";
import { cliDeps } from "../src/cli";
import { callOp } from "../src/api/ops";
import { delegate, userStartedWork } from "../src/tasks/api";
import { createTask, readTask } from "../src/tasks/store";
import { getWork } from "../src/dispatch/work";
import { loadStrategy, validateStrategy } from "../src/config/strategy";
import { runTask } from "../src/tasks/runner";
import { defaultHooks } from "../src/classify/hooks";
import { certifyExecutor, resolveEnforcementTarget } from "../src/dispatch/enforcement";
import { resolvePolicyRepoInput } from "../src/core/project-policy";
import type { Ctx } from "../src/types";
import type { TaskRecord } from "../src/tasks/types";

function setup(extra = "", git = false) {
  const ctx = fakeCtx({ now: Date.now() / 1000, ...(git ? { run: realRun } : {}) });
  mkdirSync(ctx.pacerHome, { recursive: true });
  // Strict control is certified only for headless launches (#643 made interactive the default).
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), `${/^execution:/m.test(extra) ? "" : "execution: {launch_mode: headless}\n"}planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n${extra}`);
  return { ctx, repo: git ? gitRepo() : tmpDir() };
}

async function asTTY<T>(fn: () => Promise<T>): Promise<T> {
  const stdin = process.stdin as { isTTY?: boolean }, before = stdin.isTTY, spawn = cliDeps.spawnRunner;
  stdin.isTTY = true; cliDeps.spawnRunner = () => 1;
  try { return await fn(); } finally { stdin.isTTY = before; cliDeps.spawnRunner = spawn; }
}

/** Managed by default needs an executor that can run strict work: certify claude-code for this repository. */
async function certify(ctx: Ctx, repo: string, s = loadStrategy(ctx)) {
  const binary = join(ctx.home, "claude-bin"); writeFileSync(binary, "claude");
  ctx.which = name => name === "claude" ? binary : null;
  const previousRun = ctx.run;
  ctx.run = (argv, timeout, options) => argv[0] === binary ? Promise.resolve({ code: 0, stdout: "2.1.281 (Claude Code)", stderr: "" }) : previousRun(argv, timeout, options);
  const target = await resolveEnforcementTarget(ctx, s, "claude-code", (await resolvePolicyRepoInput(ctx, repo)).path);
  await certifyExecutor(ctx, target, async () => ({ attempted: true, blocked: true, childStarted: false, entries: ["Agent", "Task"] }));
}

test("grant:false on task.delegate opts out; an app delegate is managed by default", async () => {
  const { ctx, repo } = setup();
  await certify(ctx, repo);
  const deps = { appAuthenticated: true, client: "app", spawnRunner: () => 1 };
  const managed = await callOp(ctx, "task.delegate", { goal: "a", repo }, deps) as { task_id: string };
  const plain = await callOp(ctx, "task.delegate", { goal: "b", repo, grant: false }, deps) as { task_id: string };
  expect(getWork(ctx, managed.task_id)?.options.allowDelegation).toBe(true);
  expect(getWork(ctx, plain.task_id)).toBeNull();
});



test("a conversation is not managed", () => {
  const { ctx, repo } = setup();
  const s = loadStrategy(ctx);
  const created = createTask(ctx, { brief: { goal: "talk", repo }, kind: null, requestedExecutor: null, timeoutS: 600, interactionMode: "conversation" });
  expect(userStartedWork(ctx, s, { brief: created.brief }, created, "human")).toBe(false);
  expect(userStartedWork(ctx, s, { brief: created.brief }, { ...created, interactionMode: "delegated" }, "human")).toBe(true);
});



test("a retry keeps the original's choice", async () => {
  const { ctx, repo } = setup();
  await certify(ctx, repo);
  const plain = await delegate(ctx, { brief: { goal: "a", repo }, origin: "human", grant: false }, () => 1);
  const managed = await delegate(ctx, { brief: { goal: "b", repo }, origin: "human" }, () => 1);
  expect(getWork(ctx, (await delegate(ctx, { brief: { goal: "a", repo }, origin: "human", retryOf: plain.id }, () => 1)).id)).toBeNull();
  expect(getWork(ctx, (await delegate(ctx, { brief: { goal: "b", repo }, origin: "human", retryOf: managed.id }, () => 1)).id)).not.toBeNull();
});

async function strictRun(ctx: Ctx, id: string, runAttempt: (runCtx: Ctx, cfg: { id: string; model?: string | null }, task: TaskRecord) => Promise<unknown>) {
  const repo = readTask(ctx, id)!.brief.repo;
  const s = validateStrategy({ execution: { launch_mode: "headless" }, planner: "codex", accounts: { "claude-code": { kind: "claude" }, codex: { kind: "codex", usage: "unmetered" } }, runners: { "claude-code": { models: [{ id: "provider/deep", tier: "frontier" }] } }, dispatch: { timeoutMs: 5000 } }, "test");
  const binary = join(ctx.home, "claude-bin"); writeFileSync(binary, "claude");
  ctx.which = name => name === "claude" ? binary : null;
  const previousRun = ctx.run;
  ctx.run = (argv, timeout, options) => argv[0] === binary ? Promise.resolve({ code: 0, stdout: "2.1.281 (Claude Code)", stderr: "" }) : previousRun(argv, timeout, options);
  const target = await resolveEnforcementTarget(ctx, s, "claude-code", (await resolvePolicyRepoInput(ctx, repo)).path);
  await certifyExecutor(ctx, target, async () => ({ attempted: true, blocked: true, childStarted: false, entries: ["Agent", "Task"] }));
  return runTask(ctx, id, {
    loadStrategy: () => s, hooks: defaultHooks, verifyRepo: async () => ({ files: "" }),
    computeStatus: async (c: Ctx) => ({ generatedAt: c.now, strategy: "test", planner: "codex", mode: "normal", disabled: false, calendarPace: false, providers: [{ id: "claude-code", usage: "unmetered", windows: [], binding: null, verdict: "OK", installed: true, stale: false }], executors: { ranked: [], excluded: [] } }),
    runAttempt,
  } as never);
}
const ok = (ctx: Ctx, cfg: { id: string; model?: string | null }) => ({ exec: { code: 0, stdout: "ok", stderr: "", timedOut: false }, report: "ok", attempt: { executor: cfg.id, model: cfg.model ?? null, startedAt: ctx.now, endedAt: ctx.now + 1, exitCode: 0, timedOut: false, limitHit: false, log: "" } });


