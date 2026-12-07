// A screenshot is forwarded to the service on the operator's token, so the caller's canvas scope is checked first: in an
// MCP server and the CLI, from a task worktree whose shell has no PACER_ROLE (only PACER_TASK_ID).
import { afterEach, expect, test } from "bun:test";
import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { callOp } from "../src/api/ops";
import type { ProjectState } from "../src/canvas/scan";
import { canvasCmd } from "../src/commands/canvas";
import { createMcpServer } from "../src/mcp/server";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";

const HUMAN = { participant: "human" };
const cwd = process.cwd();
afterEach(() => process.chdir(cwd));

async function project(ctx: Ctx, root: string): Promise<string> {
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [{ id: "a", file: "a.html", title: "a", x: 0, y: 0, w: 400, h: 300, status: "draft" }] }));
  writeFileSync(join(root, "a.html"), "<p>a</p>");
  return (await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState).project.id;
}

async function fixture() {
  const ctx = fakeCtx({ home: realpathSync(tmpDir()) });
  ctx.env.PACER_API = "inprocess";
  const task = createTask(ctx, { brief: { goal: "g", repo: tmpDir() }, kind: null, requestedExecutor: null, timeoutS: 60 });
  const wt = join(ctx.pacerHome, "worktrees", "repo", task.id);
  mkdirSync(wt, { recursive: true });
  const real = realpathSync(wt);
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = real; });
  const mine = await project(ctx, join(real, "design")), elsewhere = await project(ctx, join(realpathSync(tmpDir()), "other"));
  process.chdir(wt);
  // A task worktree, no PACER_ROLE and no work grant.
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_TASK_ID: task.id } };
  return { executor, mine, elsewhere, task };
}

const SCOPE = /your own worktree|unknown board/;
const cases = (f: Awaited<ReturnType<typeof fixture>>) => [
  { id: f.elsewhere, board: "a" },
  { id: f.mine, board: "a", view: "task:t-20200101-000000-abcd" },
];

test("the MCP screenshot tool refuses another project and another task's view in a task worktree", async () => {
  const f = await fixture();
  const server = createMcpServer(() => f.executor), [ct, st] = InMemoryTransport.createLinkedPair();
  await server.connect(st);
  const client = new Client({ name: "test", version: "0.0.1" });
  await client.connect(ct);
  try {
    for (const args of cases(f)) {
      const r = await client.callTool({ name: "canvas_board_screenshot", arguments: args }) as { isError?: boolean; content: { text: string }[] };
      expect(r.isError).toBe(true);
      expect(r.content[0]!.text).toMatch(SCOPE);
    }
  } finally { await client.close(); }
});

test("the CLI screenshot refuses another project and another task's view in a task worktree", async () => {
  const f = await fixture();
  for (const { id, board, view } of cases(f)) {
    const r = await canvasCmd(["screenshot", id, board, ...(view ? ["--view", view] : [])], f.executor);
    expect(r.code).not.toBe(0);
    expect(r.err).toMatch(SCOPE);
  }
});
