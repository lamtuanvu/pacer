import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import type { ProjectState } from "../src/canvas/scan";
import { findCommand } from "../src/commands";
import { canvasCmd } from "../src/commands/canvas";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";
import { createTask, updateTask } from "../src/tasks/store";

const USAGE_TEXT = "usage: pacer canvas list | open <path> | create <path> --name <name> | show <id> | boards <id> | board get <id> <board> [--view <view>] | board set <id> <board> [--title <t>] [--status draft|ready|approved] [--x <n> --y <n> --w <n> --h <n>] [--section <s>] [--viewport phone|tablet|desktop] [--variant-of <board>|none] | board remove <id> <board> | revisions <id> <board> | restore <id> <board> <hash> | export <id> --out <dir> | close <id>";
const HUMAN = { participant: "human" };
const entry = (id: string, extra: Record<string, unknown> = {}) => ({ id, file: `${id}.html`, title: id.toUpperCase(), x: 0, y: 0, w: 400, h: 300, status: "draft", ...extra });

function cliCtx(): Ctx {
  const ctx = fakeCtx();
  ctx.env.PACER_API = "inprocess";
  return ctx;
}

async function fixture(boards: Record<string, unknown>[] = [entry("a"), entry("b")]) {
  const ctx = cliCtx();
  const root = join(realpathSync(tmpDir()), "design", "app");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards }));
  writeFileSync(join(root, "a.html"), "<p>a</p>");
  const state = await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState;
  return { ctx, root, id: state.project.id };
}

test("the command is registered with the exact usage", () => {
  const cmd = findCommand("canvas");
  expect(cmd).toBeDefined();
  expect(cmd!.usage).toStartWith("canvas ");
});

test("an unknown subcommand prints the usage and exits 2", async () => {
  const r = await canvasCmd(["bogus"], cliCtx());
  expect(r.code).toBe(2);
  expect(r.err).toBe(`pacer: ${USAGE_TEXT}`);
  const none = await canvasCmd([], cliCtx());
  expect(none.code).toBe(2);
});

test("list --json prints the canvas.project.list result", async () => {
  const { ctx } = await fixture();
  const r = await canvasCmd(["list", "--json"], ctx);
  expect(r.code).toBe(0);
  expect(JSON.parse(r.out)).toEqual(JSON.parse(JSON.stringify(await callOp(ctx, "canvas.project.list", {}))));
  const text = await canvasCmd(["list"], ctx);
  expect(text.out).toContain("App");
});

test("create and open resolve relative paths to absolute", async () => {
  const ctx = cliCtx();
  const base = realpathSync(tmpDir());
  const prev = process.cwd();
  process.chdir(base);
  try {
    const created = await canvasCmd(["create", "rel-proj", "--name", "Rel", "--json"], ctx);
    expect(created.code).toBe(0);
    const state = JSON.parse(created.out) as ProjectState;
    expect(state.project.root).toBe(join(base, "rel-proj"));
    const opened = await canvasCmd(["open", "rel-proj", "--json"], ctx);
    expect(JSON.parse(opened.out).project.id).toBe(state.project.id);
  } finally { process.chdir(prev); }
  const missingName = await canvasCmd(["create", "x"], ctx);
  expect(missingName.code).toBe(2);
});

test("show prints one line per board with status, view and problem", async () => {
  const { ctx, id } = await fixture();
  const r = await canvasCmd(["show", id], ctx);
  expect(r.code).toBe(0);
  const lines = r.out.split("\n");
  expect(lines[0]).toContain(id);
  expect(lines[0]).toContain("App");
  expect(lines.find(l => l.startsWith("a "))).toMatch(/^a\s+draft\s+base\s+-\s+A$/);
  expect(lines.find(l => l.startsWith("b "))).toMatch(/^b\s+draft\s+base\s+missing_file\s+B$/);
  const boards = await canvasCmd(["boards", id, "--json"], ctx);
  expect(JSON.parse(boards.out).boards).toHaveLength(2);
  const showJson = await canvasCmd(["show", id, "--json"], ctx);
  expect(JSON.parse(showJson.out).project.id).toBe(id);
});

test("board set reads the current rev first and passes expect_rev", async () => {
  const { ctx, id } = await fixture();
  const calls: string[] = [];
  const spy = { ...ctx };
  const before = (await callOp(ctx, "canvas.project.get", { id }) as ProjectState).project.rev;
  const r = await canvasCmd(["board", "set", id, "a", "--title", "New", "--status", "ready", "--x", "10", "--y", "-20", "--w", "500", "--h", "250", "--section", "Intro", "--viewport", "phone", "--json"], spy, { onCall: (op, p) => calls.push(`${op}:${JSON.stringify(p)}`) });
  expect(r.code).toBe(0);
  expect(calls[0]).toStartWith("canvas.project.get:");
  expect(calls[1]).toStartWith("canvas.board.set:");
  expect(JSON.parse(calls[1]!.slice("canvas.board.set:".length))).toMatchObject({ id, board: "a", expect_rev: before, x: 10, y: -20, w: 500, h: 250, section: "Intro", viewport: "phone", status: "ready", title: "New" });
  const board = (JSON.parse(r.out) as ProjectState).boards.find(b => b.id === "a")!;
  expect(board).toMatchObject({ title: "New", status: "ready", x: 10, y: -20, section: "Intro", viewport: "phone" });
  const idx = JSON.parse(readFileSync(join((await callOp(ctx, "canvas.project.get", { id }) as ProjectState).project.root, "canvas.json"), "utf8"));
  expect(idx.boards[0].title).toBe("New");
});

test("board set rejects a missing change or a bad value with the usage", async () => {
  const { ctx, id } = await fixture();
  for (const args of [["board", "set", id, "a"], ["board", "set", id, "a", "--status", "bogus"], ["board", "set", id, "a", "--x", "abc"], ["board", "set", id, "a", "--viewport", "watch"], ["board", "set", id]]) {
    const r = await canvasCmd(args, ctx);
    expect(r.code).toBe(2);
    expect(r.err).toContain("usage: pacer canvas");
  }
});

test("board remove, revisions, restore and export work end to end", async () => {
  const { ctx, root, id } = await fixture();
  writeFileSync(join(root, "a.html"), "<p>a two</p>");
  await callOp(ctx, "canvas.project.get", { id });
  const revs = await canvasCmd(["revisions", id, "a", "--json"], ctx);
  expect(revs.code).toBe(0);
  const list = JSON.parse(revs.out).revisions as { hash: string }[];
  expect(list.length).toBeGreaterThan(0);
  const text = await canvasCmd(["revisions", id, "a"], ctx);
  expect(text.out).toContain(list[0]!.hash);
  const restored = await canvasCmd(["restore", id, "a", list[0]!.hash], ctx);
  expect(restored.code).toBe(0);
  const out = join(realpathSync(tmpDir()), "exported");
  const exp = await canvasCmd(["export", id, "--out", out], ctx);
  expect(exp.code).toBe(0);
  expect(existsSync(join(out, "canvas.json"))).toBe(true);
  const removed = await canvasCmd(["board", "remove", id, "b"], ctx);
  expect(removed.code).toBe(0);
  expect(JSON.parse(readFileSync(join(root, "canvas.json"), "utf8")).boards.map((b: { id: string }) => b.id)).toEqual(["a"]);
  const closed = await canvasCmd(["close", id], ctx);
  expect(closed.code).toBe(0);
  const gone = await canvasCmd(["show", id], ctx);
  expect(gone.code).toBe(2);
});

test("printed fields from boards and projects pass through the terminal sanitizer", async () => {
  const { ctx, id } = await fixture([entry("a", { title: "evil\u001b]0;pwned\u0007\u001b[31mred" })]);
  const show = await canvasCmd(["show", id], ctx);
  expect(show.out).not.toContain("\u001b");
  expect(show.out).not.toContain("\u0007");
  const json = await canvasCmd(["show", id, "--json"], ctx);
  expect(json.out).not.toContain("\u001b");
  const boards = await canvasCmd(["boards", id], ctx);
  expect(boards.out).not.toContain("\u001b");
  const list = await canvasCmd(["list"], ctx);
  expect(list.out).not.toContain("\u001b");
});

test("board get prints status, view, problem, hash and preview; --view and --json work", async () => {
  const { ctx, id } = await fixture();
  const r = await canvasCmd(["board", "get", id, "a"], ctx);
  expect(r.code).toBe(0);
  expect(r.out).toMatch(/^a\s+draft\s+base\s+-\s+A$/m);
  expect(r.out).toMatch(/hash [0-9a-f]{64}/);
  expect(r.out).toContain("preview /canvas-preview/");
  const j = JSON.parse((await canvasCmd(["board", "get", id, "a", "--view", "base", "--json"], ctx)).out);
  expect(j.id).toBe("a");
  expect(j.preview_url).toContain("/canvas-preview/");
});

test("board set --variant-of sets and none clears", async () => {
  const { ctx, id } = await fixture();
  const set = await canvasCmd(["board", "set", id, "b", "--variant-of", "a", "--json"], ctx);
  expect(JSON.parse(set.out).boards.find((b: { id: string }) => b.id === "b").variantOf).toBe("a");
  const clear = await canvasCmd(["board", "set", id, "b", "--variant-of", "none", "--json"], ctx);
  expect(JSON.parse(clear.out).boards.find((b: { id: string }) => b.id === "b").variantOf).toBeUndefined();
});

test("a person at a plain terminal approves; an executor shell is refused", async () => {
  const { ctx, root, id } = await fixture();
  const refused = await canvasCmd(["board", "set", id, "a", "--status", "approved"], ctx, { isTTY: false });
  expect(refused.code).toBe(2);
  const approved = await canvasCmd(["board", "set", id, "a", "--status", "approved", "--json"], ctx, { isTTY: true });
  expect(approved.code).toBe(0);
  expect(JSON.parse(readFileSync(join(root, "canvas.json"), "utf8")).boards[0].status).toBe("approved");

  // An executor whose worktree holds the project: only the approval is refused.
  const task = createTask(ctx, { brief: { goal: "design", repo: root }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = join(root, "..", ".."); });
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task.id } };
  const exec = await canvasCmd(["board", "set", id, "b", "--status", "approved"], executor, { isTTY: true });
  expect(exec.code).toBe(2);
  expect(exec.err).toContain("approved");
  const planner: Ctx = { ...ctx, env: { ...ctx.env, CLAUDECODE: "1" } };
  expect((await canvasCmd(["board", "set", id, "b", "--status", "approved"], planner, { isTTY: true })).code).toBe(2);
  expect(JSON.parse(readFileSync(join(root, "canvas.json"), "utf8")).boards[1].status).toBe("draft");
});

test("the command registry's summary names every subcommand, board get included", () => {
  const usage = findCommand("canvas")!.usage;
  for (const sub of ["list", "open", "create", "show", "boards", "board get", "board set", "board remove", "revisions", "restore", "export", "close"]) expect(usage).toContain(sub);
});
