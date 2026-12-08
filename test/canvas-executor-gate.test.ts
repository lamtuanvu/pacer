// An executor without a work grant runs canvas operations in its own process, under its worktree's scope (ruling P3-R9). It sets
// `ready` on its own board when no check plugin applies; when checks apply it neither skips the gate nor runs checks or a
// plugin host here: what the service stored decides, and with nothing stored the call fails closed with a clear message.
import { afterEach, expect, test } from "bun:test";
import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { callOp } from "../src/api/ops";
import { storedFindings } from "../src/canvas/findings";
import type { ProjectState } from "../src/canvas/scan";
import { canvasCmd } from "../src/commands/canvas";
import { createMcpServer } from "../src/mcp/server";
import { shutdownPlugins } from "../src/plugins";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { tmpDir } from "./helpers";
import { checkHome, enableChecker, installChecker } from "./fixtures/canvas-check-plugins";

const HUMAN = { participant: "human" };
const cwd = process.cwd();
const git = (dir: string, ...a: string[]) => { const r = Bun.spawnSync(["git", "-c", "user.email=t@example.com", "-c", "user.name=t", ...a], { cwd: dir }); if (r.exitCode) throw Error(r.stderr.toString()); };
let ctxs: Ctx[] = [];
afterEach(async () => { process.chdir(cwd); for (const c of ctxs) await shutdownPlugins(c); ctxs = []; });

const executorGet = async (who: Ctx, id: string) => ((await callOp(who, "canvas.project.get", { id })) as ProjectState).project.rev;

async function fixture(checker: boolean) {
  const ctx = checkHome();
  ctxs.push(ctx);
  if (checker) { installChecker(ctx, "fx-check-a"); await enableChecker(ctx, "fx-check-a"); }
  const repo = realpathSync(tmpDir());
  mkdirSync(join(repo, "design"), { recursive: true });
  writeFileSync(join(repo, "design", "canvas.json"), JSON.stringify({ v: 1, name: "App", kind: "fx-kind", boards: [{ id: "a", file: "a.html", title: "a", x: 0, y: 0, w: 400, h: 300, status: "draft" }] }));
  writeFileSync(join(repo, "design", "a.html"), "<body>base");
  git(repo, "init", "-q", "-b", "main"); git(repo, "add", "."); git(repo, "commit", "-qm", "base");
  const id = (await callOp(ctx, "canvas.project.open", { path: join(repo, "design") }, HUMAN) as ProjectState).project.id;
  const task = createTask(ctx, { brief: { goal: "g", repo }, kind: null, requestedExecutor: null, timeoutS: 60 });
  const wt = join(ctx.pacerHome, "worktrees", "repo", task.id);
  mkdirSync(join(wt, ".."), { recursive: true });
  git(repo, "worktree", "add", "-q", "-b", "task", wt);
  const real = realpathSync(wt);
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = real; });
  writeFileSync(join(real, "design", "a.html"), "<body>FAIL task");
  process.chdir(real);
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task.id, PACER_API: "inprocess" } };
  return { ctx, executor, id, task };
}

test("a grantless executor sets ready on its own board when no check plugin applies", async () => {
  const { executor, id } = await fixture(false);
  const r = await canvasCmd(["board", "set", id, "a", "--status", "ready"], executor);
  expect(r.err).toBe("");
  expect(r.code).toBe(0);
});

test("with a check plugin applying, a grantless executor cannot skip the gate, run checks or start the plugin: it fails closed", async () => {
  const { ctx, executor, id } = await fixture(true);
  const set = await canvasCmd(["board", "set", id, "a", "--status", "ready"], executor);
  expect(set.code).not.toBe(0);
  expect(set.err).toMatch(/not been checked/);
  const check = await canvasCmd(["check", id], executor);
  expect(check.code).not.toBe(0);
  expect(check.err).toMatch(/design checks/);
  // nothing ran: no finding was stored for any view
  expect(storedFindings(ctx, id, {})).toEqual([]);
  // the operation itself refuses an executor outside the service
  await expect(callOp(executor, "canvas.check.run", { id })).rejects.toMatchObject({ code: "not_allowed" });
  // the MCP tools take the same way
  const server = createMcpServer(() => executor), [ct, st] = InMemoryTransport.createLinkedPair();
  await server.connect(st);
  const client = new Client({ name: "t", version: "0" });
  await client.connect(ct);
  try {
    const run = await client.callTool({ name: "canvas_check_run", arguments: { id } }) as { isError?: boolean };
    expect(run.isError).toBe(true);
    const rev = await executorGet(executor, id);
    const ready = await client.callTool({ name: "canvas_board_set", arguments: { id, board: "a", status: "ready", expect_rev: rev } }) as { isError?: boolean };
    expect(ready.isError).toBe(true);
  } finally { await client.close(); }
  expect(storedFindings(ctx, id, {})).toEqual([]);
});
