// A planner-delegated executor (PACER_ROLE=executor, no work grant) works on its own board from its shell: CLI and MCP run in
// this process under its scope, and never read the operator token.
import { afterEach, expect, spyOn, test } from "bun:test";
import * as fs from "node:fs";
import { chmodSync, mkdirSync, readdirSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { callOp } from "../src/api/ops";
import { findBrowser } from "../src/canvas/browser-find";
import { reportKey } from "../src/canvas/report";
import type { ProjectState } from "../src/canvas/scan";
import { canvasCmd } from "../src/commands/canvas";
import { createMcpServer } from "../src/mcp/server";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";

const HUMAN = { participant: "human" };
const cwd = process.cwd();
const browser = findBrowser(process.env, process.platform);
const git = (dir: string, ...a: string[]) => { const r = Bun.spawnSync(["git", "-c", "user.email=t@example.com", "-c", "user.name=t", ...a], { cwd: dir }); if (r.exitCode) throw Error(r.stderr.toString()); };
const running = (text: string): string[] => Bun.spawnSync(["ps", "-axww", "-o", "pid=,command="]).stdout.toString().split("\n").filter(l => l.includes(text));
let spies: { mockRestore(): void }[] = [];
afterEach(() => { process.chdir(cwd); for (const s of spies) s.mockRestore(); spies = []; });

async function fixture(env: NodeJS.ProcessEnv = {}) {
  const ctx = fakeCtx({ home: realpathSync(tmpDir()), env: browser ? { PACER_CANVAS_BROWSER: browser, ...env } : env });
  const repo = realpathSync(tmpDir());
  mkdirSync(join(repo, "design", "system"), { recursive: true });
  writeFileSync(join(repo, "design", "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [{ id: "a", file: "a.html", title: "a", x: 0, y: 0, w: 400, h: 300, status: "draft" }] }));
  writeFileSync(join(repo, "design", "a.html"), "<body style='margin:0;background:red'>base");
  git(repo, "init", "-q", "-b", "main"); git(repo, "add", "."); git(repo, "commit", "-qm", "base");
  const id = (await callOp(ctx, "canvas.project.open", { path: join(repo, "design") }, HUMAN) as ProjectState).project.id;
  const task = createTask(ctx, { brief: { goal: "g", repo }, kind: null, requestedExecutor: null, timeoutS: 60 });
  const wt = join(ctx.pacerHome, "worktrees", "repo", task.id);
  mkdirSync(join(wt, ".."), { recursive: true });
  git(repo, "worktree", "add", "-q", "-b", "task", wt);
  const real = realpathSync(wt);
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = real; });
  writeFileSync(join(real, "design", "a.html"), "<body style='margin:0;background:rgb(0,255,0)'>task");
  const elsewhere = (await callOp(ctx, "canvas.project.open", { path: (() => { const d = join(realpathSync(tmpDir()), "other"); mkdirSync(d); writeFileSync(join(d, "canvas.json"), JSON.stringify({ v: 1, name: "O", boards: [{ id: "a", file: "a.html", title: "a", x: 0, y: 0, w: 4, h: 3, status: "draft" }] })); writeFileSync(join(d, "a.html"), "x"); return d; })() }, HUMAN) as ProjectState).project.id;
  process.chdir(real);
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task.id, PACER_API: "inprocess" } };
  return { ctx, executor, id, elsewhere, task, wt: real };
}
/** Reading the operator's token file fails the test. */
function noToken() {
  const read = fs.readFileSync;
  spies.push(spyOn(fs, "readFileSync").mockImplementation(((p: unknown, ...rest: unknown[]) => {
    if (String(p).endsWith("/token")) throw Error("the operator token was read");
    return (read as any)(p, ...rest);
  }) as never));
}

test.skipIf(!browser)("a grantless executor takes a screenshot of its own view, sets its board ready, lists revisions, and never touches the operator token", async () => {
  const { ctx, executor, id, task } = await fixture();
  noToken();
  const shot = await canvasCmd(["screenshot", id, "a", "--viewport", "200x100", "--json"], executor);
  expect(shot.err).toBe("");
  expect(shot.code).toBe(0);
  const got = JSON.parse(shot.out) as { path: string };
  const mine = reportKey(ctx, id, "a", `task:${task.id}`).key, base = reportKey(ctx, id, "a").key;
  expect(mine).not.toBe(base);
  expect(got.path).toContain(`${mine}-200x100-light.png`);
  expect((await canvasCmd(["board", "set", id, "a", "--status", "ready"], executor)).code).toBe(0);
  expect((await canvasCmd(["revisions", id, "a"], executor)).code).toBe(0);
  for (const args of [["list"], ["show", id], ["boards", id]]) expect((await canvasCmd(args, executor)).code).toBe(0);
  // the MCP tool takes the same way
  const server = createMcpServer(() => executor), [ct, st] = InMemoryTransport.createLinkedPair();
  await server.connect(st);
  const client = new Client({ name: "t", version: "0" });
  await client.connect(ct);
  try {
    const r = await client.callTool({ name: "canvas_board_screenshot", arguments: { id, board: "a", width: 200, height: 100 } }) as { isError?: boolean; structuredContent?: { path: string } };
    expect(r.isError).toBeFalsy();
    expect(r.structuredContent!.path).toContain(`${mine}-200x100-light.png`);
  } finally { await client.close(); }
}, 90000);

test("a grantless executor is refused another project, another task's view, approving, and what its scope forbids", async () => {
  const { executor, id, elsewhere } = await fixture();
  noToken();
  const refused = async (args: string[]) => { const r = await canvasCmd(args, executor); expect([args.join(" "), r.code]).toEqual([args.join(" "), 2]); return r; };
  await refused(["screenshot", elsewhere, "a"]);
  await refused(["screenshot", id, "a", "--view", "task:t-20200101-000000-abcd"]);
  await refused(["board", "set", id, "a", "--status", "approved"]);
  await refused(["show", elsewhere]);
  await refused(["boards", elsewhere]);
  await refused(["close", elsewhere]);
  await refused(["board", "remove", elsewhere, "a"]);
  await refused(["open", join(tmpDir(), "nowhere")]);
});

test("a screenshot run by the CLI that is killed leaves no browser and no profile, and prints nothing", async () => {
  const mark = `33${Math.floor(Math.random() * 1e6)}`;
  const stub = join(tmpDir(), "browser");
  writeFileSync(stub, `#!/bin/sh\nsleep ${mark} &\nsleep ${mark}\n`); chmodSync(stub, 0o755);
  const { executor, id, wt } = await fixture({ PACER_CANVAS_BROWSER: stub });
  const script = join(tmpDir(), "cli.ts");
  writeFileSync(script, `import { canvasCmd } from ${JSON.stringify(join(import.meta.dir, "../src/commands/canvas.ts"))};
    const ctx = { ...${JSON.stringify({ home: executor.home, pacerHome: executor.pacerHome, now: executor.now, env: executor.env })}, run: async () => ({ code: 1, stdout: "", stderr: "" }), which: () => null };
    const r = await canvasCmd(["screenshot", ${JSON.stringify(id)}, "a"], ctx); process.stdout.write(r.out); process.exit(r.code);`);
  const proc = Bun.spawn([process.execPath, script], { cwd: wt, env: { ...process.env }, stdout: "pipe", stderr: "ignore" });
  for (let i = 0; i < 100 && running(`sleep ${mark}`).length < 2; i++) await Bun.sleep(50);
  expect(running(`sleep ${mark}`)).toHaveLength(2);
  proc.kill("SIGTERM");
  await proc.exited;
  expect(proc.signalCode).toBe("SIGTERM");
  expect(await new Response(proc.stdout).text()).toBe("");
  await Bun.sleep(100);
  expect(running(`sleep ${mark}`)).toEqual([]);
  const left = (d: string) => { try { return readdirSync(d).filter(n => n.startsWith(`pacer-shot-${proc.pid}-`)); } catch { return []; } };
  expect([...left(require("node:os").tmpdir()), ...left("/tmp"), ...left(join(executor.pacerHome, "run"))]).toEqual([]);
}, 60000);

test("an executor cannot close the project or remove or restore a board; the person and a planner still can", async () => {
  const { ctx, executor, id, wt } = await fixture();
  // The person and the planner are not in the task worktree.
  const away = async <T>(run: () => Promise<T>): Promise<T> => { process.chdir(cwd); try { return await run(); } finally { process.chdir(wt); } };
  const rev = () => away(async () => (await callOp(ctx, "canvas.project.get", { id }) as ProjectState).project.rev);
  const hash = "0".repeat(64);
  const calls = async (): Promise<[string, Record<string, unknown>][]> => [["canvas.project.close", { id }], ["canvas.board.remove", { id, board: "a", expect_rev: await rev() }], ["canvas.board.restore", { id, board: "a", hash, expect_rev: await rev() }]];
  for (const [op, params] of await calls()) {
    let code = ""; try { await callOp(executor, op, params); } catch (e) { code = (e as { code: string }).code; }
    expect([op, code]).toEqual([op, "not_allowed"]);
  }
  for (const args of [["close", id], ["board", "remove", id, "a"]]) expect([args[0], (await canvasCmd(args, executor)).code]).toEqual([args[0], 2]);
  // nothing happened: the project is open and the board is there
  expect((await away(() => callOp(ctx, "canvas.board.list", { id })) as { boards: unknown[] }).boards.length).toBeGreaterThan(0);
  const planner: Ctx = { ...ctx, env: { ...ctx.env, CLAUDECODE: "1" } };
  const expect_rev = await rev();
  expect(await away(() => callOp(ctx, "canvas.board.remove", { id, board: "a", expect_rev }, HUMAN))).toBeTruthy();
  expect(await away(() => callOp(planner, "canvas.project.close", { id }))).toEqual({ closed: true });
});

test.skipIf(!browser)("an executor's screenshot without a browser keeps the error's hint", async () => {
  const { executor, id } = await fixture({ PACER_CANVAS_BROWSER: "none" });
  const r = await canvasCmd(["screenshot", id, "a"], executor);
  expect(r.code).not.toBe(0);
  expect(r.err).toContain("Screenshots need");
});
