import { recordApproval } from "../src/canvas/store";
import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { callOp } from "../src/api/ops";
import type { ProjectState } from "../src/canvas/scan";
import { findCommand } from "../src/commands";
import { replaceFindings, storedFindings, readGate, withIds } from "../src/canvas/findings";
import { gateRefusal } from "../src/canvas/check";
import { canvasCmd } from "../src/commands/canvas";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";
import { createTask, updateTask } from "../src/tasks/store";

const USAGE_TEXT = "usage: pacer canvas list | open <path> [--read-only | --import] | create <path> --name <name> [--kind <kind>] | show <id> | boards <id> | board get <id> <board> [--view <view>] | board add <id> <board> <file> --title <t> [--status draft|ready] [--viewport phone|tablet|desktop] [--variant-of <board>] [--section <s>] [--x <n> --y <n> --w <n> --h <n>] | board set <id> <board> [--title <t>] [--status draft|ready|approved [--override-findings]] [--x <n> --y <n> --w <n> --h <n>] [--section <s>] [--viewport phone|tablet|desktop] [--variant-of <board>|none] | board remove <id> <board> | findings <id> [--board <b>] [--view <view>] [--severity block|warn|info] | check <id> [--board <b>] [--view <view>] | revisions <id> <board> | restore <id> <board> <hash> | export <id> --out <dir> | close <id> | screenshot <id> <board> [--view <view>] [--viewport <w>x<h>] [--theme light|dark] [--out <file>] | set <id> [--send-mode batch|immediate] [--forget-check-kinds] | attach <id> [--view <view>] [--lease <lease>] | detach <id> --lease <lease> [--view <view>] | comments <id> [--board <b>] [--state open|addressed|resolved] [--lease <lease>] | reply <thread> <text> [--lease <lease>] | addressed <thread> --revision <hash> | resolve <thread> | reopen <thread> | comment <id> <board> <text> [--at <x>,<y>] [--view <view>] | send <id> [--new-agent] [--view <view>] | wait <id> --lease <lease> [--view <view>] [--confirm <hand_over>] [--timeout <s>] | build <id> <board>... [--workflow <id>] | kinds | enable <kind> [--yes] | disable <kind> | start <kind> --brief <text> [--repo <path>] [--title <t>] [--input key=value]... | -- <text> (after --, the rest is text: pacer canvas reply <thread> -- <text>)";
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

test("board add takes the file as a path from here or from the project folder, and only draft or ready", async () => {
  const { ctx, root, id } = await fixture();
  writeFileSync(join(root, "c.html"), "<p>c</p>");
  mkdirSync(join(root, "states"));
  writeFileSync(join(root, "states", "d.html"), "<p>d</p>");
  const calls: string[] = [];
  const r = await canvasCmd(["board", "add", id, "c", "c.html", "--title", "Sign-up", "--viewport", "tablet", "--json"], ctx, { onCall: op => calls.push(op) });
  expect(r.code).toBe(0);
  expect(calls).toEqual(["canvas.project.get", "canvas.board.add"]);
  expect((JSON.parse(r.out) as ProjectState).boards.find(b => b.id === "c")).toMatchObject({ file: "c.html", title: "Sign-up", w: 768, h: 1024, viewport: "tablet", status: "draft" });
  // An absolute path inside the project is made relative to its folder.
  const abs = await canvasCmd(["board", "add", id, "d", join(root, "states", "d.html"), "--title", "Error", "--variant-of", "c", "--status", "ready", "--json"], ctx);
  expect(abs.code).toBe(0);
  expect((JSON.parse(abs.out) as ProjectState).boards.find(b => b.id === "d")).toMatchObject({ file: "states/d.html", variantOf: "c", status: "ready" });
  expect(JSON.parse(readFileSync(join(root, "canvas.json"), "utf8")).boards.map((b: { id: string }) => b.id)).toEqual(["a", "b", "c", "d"]);
  // A board that is in use, approved, a missing title or a bad value never reach canvas.json.
  for (const args of [["board", "add", id, "e", "c.html"], ["board", "add", id, "e", "c.html", "--title", "E", "--status", "approved"], ["board", "add", id, "e", "--title", "E"], ["board", "add", id, "e", "c.html", "--title", "E", "--viewport", "watch"]]) {
    const bad = await canvasCmd(args, ctx);
    expect(bad.code).toBe(2);
    expect(bad.err).toContain("usage: pacer canvas");
  }
  const taken = await canvasCmd(["board", "add", id, "c", "c.html", "--title", "Again"], ctx);
  expect(taken.code).not.toBe(0);
  expect(taken.err).toContain("already in the index");
  expect(JSON.parse(readFileSync(join(root, "canvas.json"), "utf8")).boards).toHaveLength(4);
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

test("build, approve and override take the person from the same check, so an inherited agent marker refuses all three (live P5)", async () => {
  const { ctx, id } = await fixture();
  const clean = { ...ctx, env: { ...ctx.env } };
  for (const k of ["AI_AGENT", "CURSOR_AGENT", "OPENCODE", "CLAUDECODE", "PACER_PLANNER_SESSION", "PACER_ROLE", "PACER_TASK_ID"]) delete clean.env[k];
  const cmds = [["build", id, "a"], ["board", "set", id, "a", "--status", "approved"], ["board", "set", id, "a", "--status", "ready", "--override-findings"]];
  // A terminal that carries a harness's marker is an agent's (as when `live pacer` is run from an agent session): none of the three is the person's.
  for (const marker of [{ AI_AGENT: "claude-code" }, { CLAUDECODE: "1" }]) {
    const agent: Ctx = { ...clean, env: { ...clean.env, ...marker } };
    for (const args of cmds) expect((await canvasCmd(args, agent, { isTTY: true })).code).toBe(2);
  }
  // A clean terminal is the person for build too: with no service it says the service is needed, not that it is the person's step.
  const built = await canvasCmd(cmds[0]!, clean, { isTTY: true });
  expect(built.err).toContain("needs the running pacer service");
  expect(built.err).not.toContain("for the person");
});

test("the command registry's summary names every subcommand, board get included", () => {
  const usage = findCommand("canvas")!.usage;
  for (const sub of ["list", "open", "create", "show", "boards", "board get", "board add", "board set", "board remove", "revisions", "restore", "export", "close"]) expect(usage).toContain(sub);
});

// Comments, attachments and hand-over. The person acts only from a terminal; an agent runs in its own environment.
const person = { isTTY: true };
const agent = (ctx: Ctx): Ctx => ({ ...ctx, env: { ...ctx.env, CLAUDECODE: "1" } });
const asExecutor = (ctx: Ctx, taskId: string): Ctx => ({ ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: taskId } });
const parse = (r: { code: number; out: string; err: string }) => { expect(r.err).toBe(""); expect(r.code).toBe(0); return JSON.parse(r.out); };

test("comment adds a draft as the person, with a position and a view; send delivers it", async () => {
  const { ctx, id } = await fixture();
  const added = parse(await canvasCmd(["comment", id, "a", "Make it blue", "--at", "10,20.5", "--json"], ctx, person));
  expect(added.thread).toMatchObject({ state: "open", delivery: "draft", anchor: { board: "a", view: "base", file: "a.html", boardX: 10, boardY: 20.5 } });
  expect(added.thread.comments[0]).toMatchObject({ author: "human", text: "Make it blue" });
  const text = await canvasCmd(["comment", id, "a", "No position"], ctx, person);
  expect(text.code).toBe(0);
  expect(text.out).toContain("cth_");
  const unknown = await canvasCmd(["comment", id, "nope", "x"], ctx, person);
  expect(unknown.code).toBe(2);
  expect((await canvasCmd(["comment", id, "a", "x", "--at", "abc"], ctx, person)).code).toBe(2);
  const sent = parse(await canvasCmd(["send", id, "--json"], ctx, person));
  expect(sent.threads.map((t: { delivery: string }) => t.delivery)).toEqual(["queued", "queued"]);
  expect((await canvasCmd(["send", id], ctx, person)).code).toBe(2);
});

test("comment, send, resolve, reopen and set act as the person only from a terminal", async () => {
  const { ctx, id } = await fixture();
  const task = createTask(ctx, { brief: { goal: "g", repo: tmpDir() }, kind: null, requestedExecutor: null, timeoutS: 60 });
  const thread = parse(await canvasCmd(["comment", id, "a", "hello", "--json"], ctx, person)).thread.id as string;
  const commands = [["comment", id, "a", "x"], ["send", id], ["resolve", thread], ["reopen", thread], ["set", id, "--send-mode", "immediate"]];
  const unattended: Record<string, Ctx> = { executor: asExecutor(ctx, task.id), planner: agent(ctx), plain: ctx };
  for (const [who, caller] of Object.entries(unattended)) {
    for (const args of commands) {
      // Even a terminal does not make an agent session the person.
      const r = await canvasCmd(args, caller, who === "plain" ? { isTTY: false } : person);
      expect({ who, args: args[0], code: r.code }).toEqual({ who, args: args[0], code: 2 });
      expect(r.err).toContain("pacer:");
    }
  }
  const state = parse(await canvasCmd(["show", id, "--json"], ctx));
  expect(state.project.sendMode).toBe("batch");
  expect((await canvasCmd(["resolve", thread], ctx, person)).code).toBe(0);
  expect((await canvasCmd(["reopen", thread], ctx, person)).code).toBe(0);
  const set = await canvasCmd(["set", id, "--send-mode", "immediate", "--json"], ctx, person);
  expect(parse(set).project.sendMode).toBe("immediate");
  expect((await canvasCmd(["set", id, "--send-mode", "bogus"], ctx, person)).code).toBe(2);
  expect((await canvasCmd(["set", id], ctx, person)).code).toBe(2);
});

test("attach prints the lease; comments, reply, addressed and detach take it", async () => {
  const { ctx, root, id } = await fixture();
  const bot = agent(ctx);
  const attached = parse(await canvasCmd(["attach", id, "--json"], bot));
  const lease = attached.attachment.lease as string;
  expect(lease).toMatch(/^cat_/);
  const line = await canvasCmd(["attach", id, "--lease", lease], bot);
  expect(line.out).toContain(lease);
  // Another session of the same agent cannot take the view while this lease is live.
  expect((await canvasCmd(["attach", id], bot)).code).toBe(2);
  const thread = parse(await canvasCmd(["comment", id, "a", "Make it blue", "--json"], ctx, person)).thread.id as string;
  await canvasCmd(["send", id], ctx, person);
  const listed = parse(await canvasCmd(["comments", id, "--board", "a", "--state", "open", "--lease", lease, "--json"], bot));
  expect(listed.threads.map((t: { id: string }) => t.id)).toEqual([thread]);
  const text = await canvasCmd(["comments", id], ctx, person);
  expect(text.out).toContain(thread);
  expect(text.out).toContain("Make it blue");
  expect((await canvasCmd(["comments", id, "--state", "bogus"], ctx)).code).toBe(2);
  const replied = parse(await canvasCmd(["reply", thread, "On it", "--lease", lease, "--json"], bot));
  expect(replied.thread.comments.at(-1).text).toBe("On it");
  writeFileSync(join(root, "a.html"), "<p>blue</p>");
  const hash = (parse(await canvasCmd(["revisions", id, "a", "--json"], ctx)).revisions as { hash: string }[])[0]!.hash;
  const addressed = parse(await canvasCmd(["addressed", thread, "--revision", hash, "--json"], bot));
  expect(addressed.thread.state).toBe("addressed");
  expect((await canvasCmd(["addressed", thread], bot)).code).toBe(2);
  expect((await canvasCmd(["resolve", thread], bot)).code).toBe(2);
  expect(parse(await canvasCmd(["detach", id, "--lease", lease, "--json"], bot)).detached).toBe(true);
  expect((await canvasCmd(["detach", id], bot)).code).toBe(2);
});

test("after -- the rest is text, so a comment or reply that looks like a flag can be sent", async () => {
  const { ctx, id } = await fixture();
  const bot = agent(ctx);
  const lease = parse(await canvasCmd(["attach", id, "--json"], bot)).attachment.lease as string;
  expect((await canvasCmd(["comment", id, "a", "--hello"], ctx, person)).code).toBe(2);
  const thread = parse(await canvasCmd(["comment", id, "a", "--json", "--", "--hello"], ctx, person)).thread;
  expect(thread.comments[0].text).toBe("--hello");
  expect((await canvasCmd(["send", id], ctx, person)).code).toBe(0);
  const replied = parse(await canvasCmd(["reply", thread.id, "--lease", lease, "--json", "--", "--json"], bot));
  expect(replied.thread.comments.at(-1).text).toBe("--json");
});

test("wait prints the threads as JSON with a hand_over, and --confirm settles them", async () => {
  const { ctx, id } = await fixture();
  const bot = agent(ctx);
  const lease = parse(await canvasCmd(["attach", id, "--json"], bot)).attachment.lease as string;
  const thread = parse(await canvasCmd(["comment", id, "a", "Make it blue", "--json"], ctx, person)).thread.id as string;
  await canvasCmd(["send", id], ctx, person);
  const first = parse(await canvasCmd(["wait", id, "--lease", lease, "--timeout", "2", "--json"], bot));
  expect(first.threads.map((t: { id: string }) => t.id)).toEqual([thread]);
  expect(first.hand_over).toMatch(/^cbt_/);
  expect(JSON.stringify(first)).not.toContain(lease);
  const text = await canvasCmd(["wait", id, "--lease", lease, "--timeout", "2"], bot);
  expect(text.out).toContain(thread);
  expect(text.out).toContain("hand_over");
  const done = parse(await canvasCmd(["wait", id, "--lease", lease, "--confirm", first.hand_over, "--timeout", "1", "--json"], bot));
  expect(done).toMatchObject({ threads: [], hand_over: null, timedOut: true });
  const idle = await canvasCmd(["wait", id, "--lease", lease, "--timeout", "1"], bot);
  expect(idle.code).toBe(0);
  expect(idle.out).toContain("no comments");
  for (const args of [["wait", id], ["wait", id, "--lease", lease, "--timeout", "0"], ["wait", id, "--lease", lease, "--timeout", "abc"]]) expect((await canvasCmd(args, bot)).code).toBe(2);
});

test("wait says when the person approved a board, so the agent stops", async () => {
  const { ctx, id } = await fixture();
  const bot = agent(ctx);
  const lease = parse(await canvasCmd(["attach", id, "--json"], bot)).attachment.lease as string;
  const waiting = canvasCmd(["wait", id, "--lease", lease, "--timeout", "20"], bot);
  await Bun.sleep(200);
  recordApproval(ctx, id, "a", "1".repeat(64));
  const got = await waiting;
  expect(got.code).toBe(0);
  expect(got.out).toContain("approved: a (the person approved this board; stop waiting)");
});

test("an executor's comment commands run in its own environment and reach only its view", async () => {
  const { ctx, id } = await fixture();
  const task = createTask(ctx, { brief: { goal: "g", repo: tmpDir() }, kind: null, requestedExecutor: null, timeoutS: 60 });
  const r = await canvasCmd(["attach", id, "--json"], asExecutor(ctx, task.id));
  // The fixture project lies outside this executor's worktree.
  expect(r.code).toBe(2);
  expect(r.err).toContain("pacer:");
});

test("comments and export run in this process as the person from a terminal, so their drafts show", async () => {
  const { ctx, id } = await fixture();
  await canvasCmd(["comment", id, "a", "my private draft"], ctx, person);
  const listed = parse(await canvasCmd(["comments", id, "--json"], ctx, person));
  expect(listed.threads).toHaveLength(1);
  expect(listed.threads[0].delivery).toBe("draft");
  const out = join(realpathSync(tmpDir()), "exported");
  const calls: string[] = [];
  const exp = await canvasCmd(["export", id, "--out", out], ctx, { ...person, onCall: op => calls.push(op) });
  expect(exp.code).toBe(0);
  expect(calls).toEqual(["canvas.project.export"]);
  expect(readFileSync(join(out, "comments.json"), "utf8")).toContain("my private draft");
});

test("drafts stay the person's: comments and export show an agent only sent comments, a terminal without agent markers sees all", async () => {
  const { ctx, root, id } = await fixture();
  const worktree = realpathSync(tmpDir());
  // The executor's worktree holds the project, so its commands run and the check is real.
  const projectWorktree = dirname(dirname(root));
  const task = createTask(ctx, { brief: { goal: "g", repo: projectWorktree }, kind: null, requestedExecutor: null, timeoutS: 60 });
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = projectWorktree; });
  void worktree;
  const mine = async (text: string) => parse(await canvasCmd(["comment", id, "a", text, "--json"], ctx, person)).thread.id as string;
  await mine("NEVER-SENT-DRAFT");
  const sent = await mine("SENT-COMMENT");
  await canvasCmd(["send", id, "--json"], ctx, person).then(() => undefined);
  // send took both drafts; take the first back to a draft by adding a fresh one and a follow-up on the sent thread.
  await callOp(ctx, "canvas.comment.add", { id, anchor: { board: "a", view: "base", file: "a.html", boardX: 0, boardY: 0 }, text: "SECOND-NEVER-SENT" }, HUMAN);
  await canvasCmd(["reply", sent, "UNSENT-FOLLOW-UP"], ctx, person);
  const environments: Record<string, { caller: Ctx; tty: boolean }> = {
    claudeCodePlanner: { caller: agent(ctx), tty: true },
    plannerSession: { caller: { ...ctx, env: { ...ctx.env, PACER_PLANNER_SESSION: "claude-code:s1" } }, tty: true },
    codexSession: { caller: { ...ctx, env: { ...ctx.env, CODEX_THREAD_ID: "abc" } }, tty: true },
    cursorAgent: { caller: { ...ctx, env: { ...ctx.env, CURSOR_AGENT: "1" } }, tty: true },
    plainScript: { caller: ctx, tty: false },
    executor: { caller: asExecutor(ctx, task.id), tty: true },
  };
  const secrets = ["SECOND-NEVER-SENT", "UNSENT-FOLLOW-UP"];
  for (const [name, { caller, tty }] of Object.entries(environments)) {
    const listed = await canvasCmd(["comments", id, "--json"], caller, { isTTY: tty });
    // Every environment runs the command and sees the sent thread: none of these passes on empty output.
    expect({ name, code: listed.code }).toEqual({ name, code: 0 });
    expect({ name, shown: listed.out.includes("SENT-COMMENT") }).toEqual({ name, shown: true });
    for (const s of secrets) expect({ name, leaked: listed.out.includes(s) }).toEqual({ name, leaked: false });
    // An executor may write only inside its worktree.
    const out = join(projectWorktree, `exported-${name}`);
    const exp = await canvasCmd(["export", id, "--out", out], caller, { isTTY: tty });
    expect({ name, code: exp.code }).toEqual({ name, code: 0 });
    const file = readFileSync(join(out, "comments.json"), "utf8");
    expect({ name, shown: file.includes("SENT-COMMENT") }).toEqual({ name, shown: true });
    for (const s of secrets) expect({ name, leaked: file.includes(s) }).toEqual({ name, leaked: false });
  }
  // Positive: the same calls show the sent thread to an agent, and everything to the person.
  const seen = await canvasCmd(["comments", id, "--json"], agent(ctx), { isTTY: true });
  expect(seen.code).toBe(0);
  expect(seen.out).toContain("SENT-COMMENT");
  const all = await canvasCmd(["comments", id, "--json"], ctx, person);
  for (const s of ["SENT-COMMENT", ...secrets]) expect(all.out).toContain(s);
  const out = join(realpathSync(tmpDir()), "exported-person");
  await canvasCmd(["export", id, "--out", out], ctx, person);
  const file = readFileSync(join(out, "comments.json"), "utf8");
  for (const s of secrets) expect(file).toContain(s);
  void root;
});

test("an agent in a terminal is not the person: marked by its harness, or holding a lease", async () => {
  const { ctx, id } = await fixture();
  const cursor: Ctx = { ...ctx, env: { ...ctx.env, CURSOR_AGENT: "1" } };
  const lease = parse(await canvasCmd(["attach", id, "--json"], cursor, person)).attachment.lease as string;
  const thread = parse(await canvasCmd(["comment", id, "a", "Make it blue", "--json"], ctx, person)).thread.id as string;
  await canvasCmd(["send", id], ctx, person);
  const replied = parse(await canvasCmd(["reply", thread, "Done", "--json"], cursor, person));
  expect(replied.thread.comments.at(-1)).toMatchObject({ author: "external:local", text: "Done" });
  expect((await canvasCmd(["resolve", thread], cursor, person)).code).toBe(2);
  // Only agents hold leases, so a call with one is an agent's whatever its environment says.
  const unmarked = parse(await canvasCmd(["reply", thread, "Also this", "--lease", lease, "--json"], ctx, person));
  expect(unmarked.thread.comments.at(-1).author).toBe("external:local");
  expect(unmarked.thread.delivery).not.toBe("draft");
});

test("send says why a batch is still queued", async () => {
  const { ctx, id } = await fixture();
  await canvasCmd(["comment", id, "a", "x"], ctx, person);
  expect((await canvasCmd(["send", id], ctx, person)).out).toContain("(No agent is attached.)");
});

test("screenshot: the service takes it, --out gets a copy, and bad flags are refused", async () => {
  const { ctx, id } = await fixture();
  expect(await canvasCmd(["screenshot", id, "a"], ctx)).toMatchObject({ code: 2, out: "", err: expect.stringContaining("requires a running service") });
  for (const bad of [[id], [id, "a", "--viewport", "390"], [id, "a", "--viewport", "390x844x2"], [id, "a", "--theme", "blue"]]) expect((await canvasCmd(["screenshot", ...bad], ctx)).err).toBe(`pacer: ${USAGE_TEXT}`);
  // A stand-in for the service.
  const shot = join(tmpDir(), "shot.png"), asked: unknown[] = [];
  writeFileSync(shot, "PNG");
  let reply = () => Response.json({ result: { path: shot, width: 390, height: 844 } });
  const server = Bun.serve({ hostname: "127.0.0.1", port: 0, async fetch(req) {
    const { pathname } = new URL(req.url);
    if (pathname === "/health") return new Response("ok", { headers: { "x-pacer": "1" } });
    asked.push([pathname, await req.json()]);
    return reply();
  } });
  try {
    writeFileSync(join(ctx.pacerHome, "token"), "t");
    const live: Ctx = { ...ctx, env: { ...ctx.env, PACER_API: undefined, PACER_PORT: String(server.port) } }, out = join(tmpDir(), "out.png");
    expect((await canvasCmd(["screenshot", id, "a"], live)).out).toBe(`${shot}  390x844`);
    expect(JSON.parse((await canvasCmd(["screenshot", id, "a", "--viewport", "390x844", "--theme", "dark", "--view", "task:t", "--out", out, "--json"], live)).out)).toEqual({ path: out, width: 390, height: 844 });
    expect(readFileSync(out, "utf8")).toBe("PNG");
    expect(asked).toEqual([["/v3/ops/canvas.board.screenshot", { id, board: "a" }], ["/v3/ops/canvas.board.screenshot", { id, board: "a", view: "task:t", viewport: { w: 390, h: 844 }, theme: "dark" }]]);
    reply = () => Response.json({ error: { code: "unavailable", message: "no_renderer", hint: "Install one." } }, { status: 503 });
    expect((await canvasCmd(["screenshot", id, "a"], live)).err).toBe("pacer: no_renderer: Install one.");
  } finally { server.stop(true); }
});

test("acceptance2 bug 3: a rule and element that fires in both themes is one row that lists both, and every count counts rows", async () => {
  const { ctx, id } = await fixture();
  const state = (await callOp(ctx, "canvas.project.get", { id }, HUMAN)) as ProjectState;
  const hash = state.boards.find(b => b.id === "a")!.hash!;
  const both = (rule: string, selector: string) => (["light", "dark"] as const).map(theme => ({ plugin: "fx", rule, severity: "block" as const, message: `${rule} fails`, selector, viewport: "desktop" as const, theme }));
  replaceFindings(ctx, id, "base", "a", withIds(id, "base", "a", hash, [...both("a11y.contrast", "#a"), ...both("a11y.name", "#b"),
    { plugin: "fx", rule: "a11y.contrast", severity: "block", message: "a11y.contrast fails", selector: "#a", viewport: "desktop", theme: "dark" }]));
  const out = (await canvasCmd(["findings", id, "--board", "a"], ctx)).out.split("\n");
  // A notice, two rows (not four findings), and the count says rows.
  expect(out.length).toBe(4);
  expect(out[1]).toContain("desktop light, dark");
  expect(out[2]).toContain("desktop light, dark");
  expect(out[3]).toBe("2 findings (2 blocking, 0 warn, 0 info; a finding in both themes counts once)");
  // The board's status note and the gate count the same rows.
  const blocks = storedFindings(ctx, id, { board: "a" }).filter(f => f.severity === "block");
  expect(blocks.length).toBe(5 - 1); // four stored: the stray dark duplicate of #a is the same finding
  expect(gateRefusal("a", "ready", blocks)).toContain("has 2 blocking findings open");
  expect(readGate(ctx, id, () => "k").open("base", "a", "a.html", hash)).toBe(2);
});

test("findings: lists them one line each with control sequences removed; check needs the service; the override flag needs a status", async () => {
  const { ctx, id } = await fixture();
  expect(await canvasCmd(["findings", id], ctx)).toMatchObject({ code: 0, out: "no findings" });
  const hash = ((await callOp(ctx, "canvas.project.get", { id }, HUMAN)) as ProjectState).boards.find(b => b.id === "a")!.hash!;
  replaceFindings(ctx, id, "base", "a", withIds(id, "base", "a", hash, [{ plugin: "fx", rule: "r1", severity: "block", message: "bad \u001b[2Jcolour\nsecond line", selector: "#x" }]));
  const out = (await canvasCmd(["findings", id, "--board", "a"], ctx)).out;
  // One line per finding, after the line that says a plugin wrote them, and a count of rows at the end.
  expect(out.split("\n").length).toBe(3);
  expect(out.split("\n")[2]).toBe("1 finding (1 blocking, 0 warn, 0 info; a finding in both themes counts once)");
  expect(out.split("\n")[0]).toContain("plugin fx, not from pacer or the user");
  expect(out).toContain("block");
  expect(out).toContain("fx:r1");
  expect(out).not.toContain("\u001b");
  const json = JSON.parse((await canvasCmd(["findings", id, "--severity", "block", "--json"], ctx)).out);
  expect(json.findings.length).toBe(1);
  expect((await canvasCmd(["findings", id, "--severity", "loud"], ctx)).err).toBe(`pacer: ${USAGE_TEXT}`);
  expect(await canvasCmd(["check", id], ctx)).toMatchObject({ code: 2, err: expect.stringContaining("requires a running service") });
  expect((await canvasCmd(["board", "set", id, "a", "--override-findings"], ctx)).err).toBe(`pacer: ${USAGE_TEXT}`);
  expect((await canvasCmd(["board", "set", id, "a", "--status", "draft", "--override-findings"], ctx)).err).toBe(`pacer: ${USAGE_TEXT}`);
});
