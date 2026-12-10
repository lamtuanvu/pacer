import { expect, test } from "bun:test";
import { mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { callOp } from "../src/api/ops";
import { attachmentOf } from "../src/canvas/attach";
import { getThread } from "../src/canvas/comments";
import type { ProjectState } from "../src/canvas/scan";
import { listRevisions } from "../src/canvas/store";
import { createMcpServer } from "../src/mcp/server";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";
import { createTask, updateTask } from "../src/tasks/store";
import { issueWorkGrant, registerWork } from "../src/dispatch/work";
import { startServer } from "../src/serve/http";

const HUMAN = { participant: "human" };
const CANVAS_TOOLS = ["canvas_project_open", "canvas_project_create", "canvas_get", "canvas_board_set", "canvas_board_add", "canvas_board_screenshot", "canvas_attach", "canvas_comments_list", "canvas_comments_wait", "canvas_comment_reply", "canvas_comment_addressed"];
const entry = (id: string) => ({ id, file: `${id}.html`, title: id, x: 0, y: 0, w: 400, h: 300, status: "draft" });
const at = { board: "a", view: "base", file: "a.html", selector: "h1", boardX: 1, boardY: 2 };

type Reply = { isError?: boolean; structuredContent?: any; content: { text: string }[] };

async function setup() {
  const ctx = fakeCtx();
  ctx.env.CLAUDECODE = "1";
  const root = join(realpathSync(tmpDir()), "design");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [entry("a")] }));
  writeFileSync(join(root, "a.html"), "<h1>a</h1>");
  const id = (await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState).project.id;
  const server = createMcpServer(() => ctx);
  const [ct, st] = InMemoryTransport.createLinkedPair();
  await server.connect(st);
  const client = new Client({ name: "test", version: "0.0.1" });
  await client.connect(ct);
  const call = async (name: string, args: Record<string, unknown> = {}) => await client.callTool({ name, arguments: args }) as Reply;
  // The person is not a planner session: a context without the planner's environment.
  const person: Ctx = { ...ctx, env: { ...ctx.env } };
  delete person.env.CLAUDECODE;
  const comment = async (text = "Make it blue") => {
    const thread = (await callOp(person, "canvas.comment.add", { id, anchor: at, text }, HUMAN) as { thread: { id: string } }).thread.id;
    await callOp(person, "canvas.comment.send", { id }, HUMAN);
    return thread;
  };
  return { ctx, client, call, id, root, comment };
}

test("a planner adds a board with canvas_board_add, and an invalid status never reaches canvas.json", async () => {
  const { call, id, root } = await setup();
  writeFileSync(join(root, "b.html"), "<h1>b</h1>");
  const rev = (await call("canvas_get", { id })).structuredContent.project.rev as number;
  const added = await call("canvas_board_add", { id, board: "b", file: "b.html", title: "Second", variant_of: "a", expect_rev: rev });
  expect(added.isError).toBeFalsy();
  expect(added.structuredContent.boards.find((b: { id: string }) => b.id === "b")).toMatchObject({ title: "Second", variantOf: "a", status: "draft", x: 480, y: 0 });
  for (const status of ["approved", "in-review"]) {
    const refused = await call("canvas_board_add", { id, board: "c", file: "b.html", title: "C", status, expect_rev: added.structuredContent.project.rev });
    expect(refused.isError).toBe(true);
  }
  expect(JSON.parse(readFileSync(join(root, "canvas.json"), "utf8")).boards.map((b: { id: string }) => b.id)).toEqual(["a", "b"]);
});

test("planner and grant sessions list the canvas tools", async () => {
  const { client } = await setup();
  const names = (await client.listTools()).tools.map(t => t.name);
  for (const n of CANVAS_TOOLS) expect(names).toContain(n);
  const grant = fakeCtx({ env: { PACER_WORK_GRANT: "grant-token" } });
  const server = createMcpServer(() => grant);
  const [ct, st] = InMemoryTransport.createLinkedPair();
  await server.connect(st);
  const other = new Client({ name: "test", version: "0.0.1" });
  await other.connect(ct);
  const scoped = (await other.listTools()).tools.map(t => t.name);
  for (const n of CANVAS_TOOLS) expect(scoped).toContain(n);
  await other.close();
});

test("project tools map to their operations and never show the project token or preview address", async () => {
  const { ctx, call, id, root } = await setup();
  const fresh = join(realpathSync(tmpDir()), "fresh");
  const created = await call("canvas_project_create", { path: fresh, name: "Fresh" });
  expect(created.isError).toBeFalsy();
  expect(created.structuredContent.project.name).toBe("Fresh");
  const opened = await call("canvas_project_open", { path: root });
  expect(opened.structuredContent.project.id).toBe(id);
  const got = await call("canvas_get", { id });
  expect(got.structuredContent.boards.map((b: { id: string }) => b.id)).toEqual(["a"]);
  const board = await call("canvas_get", { id, board: "a" });
  expect(board.structuredContent).toMatchObject({ id: "a", view: "base" });
  const token = (await callOp(ctx, "canvas.project.get", { id }) as ProjectState).project.token;
  expect(token).toBeTruthy();
  for (const r of [created, opened, got, board]) {
    expect(JSON.stringify(r)).not.toContain(token);
    expect(JSON.stringify(r)).not.toContain("canvas-preview");
    expect(r.structuredContent.project?.token).toBeUndefined();
    expect(r.structuredContent.preview_base).toBeUndefined();
    expect(r.structuredContent.preview_url).toBeUndefined();
  }
  const rev = got.structuredContent.project.rev;
  const set = await call("canvas_board_set", { id, board: "a", expect_rev: rev, title: "Home", status: "ready", x: 5 });
  expect(set.isError).toBeFalsy();
  expect(set.structuredContent.boards[0]).toMatchObject({ title: "Home", status: "ready", x: 5 });
  expect(JSON.stringify(set)).not.toContain(token);
  const stale = await call("canvas_board_set", { id, board: "a", expect_rev: rev, title: "Again" });
  expect(stale.isError).toBe(true);
  expect(stale.content[0]!.text).toContain("revision");
  const approve = await call("canvas_board_set", { id, board: "a", expect_rev: set.structuredContent.project.rev, status: "approved" });
  expect(approve.isError).toBe(true);
});

test("attach returns the lease only to its caller; wait hands comments over and confirms them", async () => {
  const { ctx, call, id, comment } = await setup();
  const attached = await call("canvas_attach", { id });
  const lease = attached.structuredContent.attachment.lease as string;
  expect(lease).toMatch(/^cat_/);
  expect(JSON.stringify(await call("canvas_get", { id }))).not.toContain(lease);
  const thread = await comment();
  const first = await call("canvas_comments_wait", { id, lease, timeout_s: 5 });
  expect(first.structuredContent.threads.map((t: { id: string }) => t.id)).toEqual([thread]);
  const handOver = first.structuredContent.hand_over as string;
  expect(handOver).toMatch(/^cbt_/);
  expect(JSON.stringify(first)).not.toContain(lease);
  // Unconfirmed comments come back at once; a null confirm is dropped, not sent.
  const again = await call("canvas_comments_wait", { id, lease, confirm: null, timeout_s: 5 });
  expect(again.isError).toBeFalsy();
  expect(again.structuredContent.threads.map((t: { id: string }) => t.id)).toEqual([thread]);
  expect(getThread(ctx, thread)!.delivery).not.toBe("read");
  const done = await call("canvas_comments_wait", { id, lease, confirm: again.structuredContent.hand_over, timeout_s: 1 });
  expect(done.isError).toBeFalsy();
  expect(done.structuredContent).toMatchObject({ threads: [], hand_over: null });
  expect(getThread(ctx, thread)!.delivery).toBe("read");
});

test("list, reply and addressed work on a thread with the lease", async () => {
  const { ctx, call, id, comment } = await setup();
  const lease = (await call("canvas_attach", { id })).structuredContent.attachment.lease as string;
  const thread = await comment();
  const waited = await call("canvas_comments_wait", { id, lease, timeout_s: 5 });
  expect(waited.structuredContent.threads).toHaveLength(1);
  const listed = await call("canvas_comments_list", { id, lease, board: "a", state: "open" });
  expect(listed.structuredContent.threads.map((t: { id: string }) => t.id)).toEqual([thread]);
  expect(JSON.stringify(listed)).not.toContain(lease);
  expect(getThread(ctx, thread)!.delivery).toBe("read");
  const replied = await call("canvas_comment_reply", { thread, text: "Done, now blue.", lease });
  expect(replied.isError).toBeFalsy();
  expect(replied.structuredContent.thread.comments.at(-1).text).toBe("Done, now blue.");
  const hash = listRevisions(ctx, id, "a.html")[0]!.hash;
  const addressed = await call("canvas_comment_addressed", { thread, revision: hash });
  expect(addressed.structuredContent.thread.state).toBe("addressed");
  const resolved = await call("canvas_comment_addressed", { thread, revision: "x".repeat(64) });
  expect(resolved.isError).toBe(true);
});

test("the wait tool tells the agent to confirm before editing and states the timeouts", async () => {
  const { client } = await setup();
  const tools = (await client.listTools()).tools;
  const wait = tools.find(t => t.name === "canvas_comments_wait")!;
  expect(wait.description).toMatch(/default 600/);
  expect(wait.description).toMatch(/max(imum)? 3000/);
  expect(wait.description).toContain("hand_over");
  expect(wait.description).toMatch(/before editing/i);
  expect(wait.description).toMatch(/confirm/);
  expect(wait.description).toMatch(/omit/i);
  expect(wait.description).toMatch(/addressed does not confirm/);
  // The non-blocking routes come before the confirming wait, which needs a small timeout_s.
  const text = wait.description!;
  expect(text.indexOf("canvas_comments_list or canvas_comment_reply with the lease")).toBeGreaterThan(-1);
  expect(text.indexOf("canvas_comments_list or canvas_comment_reply with the lease")).toBeLessThan(text.indexOf("as confirm to canvas_comments_wait"));
  expect(text).toMatch(/small timeout_s \(1 is the minimum\)/);
  const addressed = tools.find(t => t.name === "canvas_comment_addressed")!;
  expect(addressed.description).toMatch(/does not confirm receipt[^.]*canvas_comments_list or canvas_comment_reply with your lease[^.]*small timeout_s/);
  expect(addressed.description).toMatch(/wait again/);
  expect(wait.description).toMatch(/End every round[^.]*canvas_comments_wait/);
  expect(wait.description).toMatch(/timedOut is true[^.]*call it again/);
  expect(wait.description).toMatch(/canvas_comments_list or canvas_comment_reply/);
  expect((wait.inputSchema as any).properties.timeout_s).toMatchObject({ minimum: 1, maximum: 3000 });
});

test("a wait stops when its client cancels the call", async () => {
  const { ctx, client, call, id, comment } = await setup();
  const lease = (await call("canvas_attach", { id })).structuredContent.attachment.lease as string;
  const view = (attachment: Ctx) => attachmentOf(attachment, id, "base");
  const controller = new AbortController();
  const pending = client.callTool({ name: "canvas_comments_wait", arguments: { id, lease, timeout_s: 60 } }, undefined, { signal: controller.signal });
  pending.catch(() => {});
  for (let i = 0; i < 100 && !view(ctx)?.waitingUntil; i++) await Bun.sleep(20);
  expect(view(ctx)?.waitingUntil).toBeTruthy();
  controller.abort();
  for (let i = 0; i < 100 && view(ctx)?.waitingUntil; i++) await Bun.sleep(20);
  expect(view(ctx)?.waitingUntil ?? null).toBeNull();
  // Comments that arrive now are not handed to the cancelled call.
  const thread = await comment();
  await Bun.sleep(300);
  expect(getThread(ctx, thread)!.delivery).toBe("queued");
});

// Drafts are the person's: an agent never reads an unsent comment, in either session mode.
async function draftFixture() {
  const ctx = fakeCtx();
  const worktree = realpathSync(tmpDir());
  const root = join(worktree, "design");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [entry("a")] }));
  writeFileSync(join(root, "a.html"), "<h1>a</h1>");
  const id = (await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState).project.id;
  const task = createTask(ctx, { brief: { goal: "design", repo: worktree }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = worktree; });
  const add = async (text: string) => (await callOp(ctx, "canvas.comment.add", { id, anchor: at, text }, HUMAN) as { thread: { id: string } }).thread.id;
  await add("NEVER-SENT-DRAFT");
  const sent = await add("SENT-COMMENT");
  await callOp(ctx, "canvas.comment.send", { id, threads: [sent] }, HUMAN);
  await callOp(ctx, "canvas.comment.reply", { thread: sent, text: "UNSENT-FOLLOW-UP" }, HUMAN);
  return { ctx, id, task, add };
}
async function listThrough(ctx: Ctx, args: Record<string, unknown>) {
  const server = createMcpServer(() => ctx);
  const [ct, st] = InMemoryTransport.createLinkedPair();
  await server.connect(st);
  const client = new Client({ name: "test", version: "0.0.1" });
  await client.connect(ct);
  try { return await client.callTool({ name: "canvas_comments_list", arguments: args }) as Reply; }
  finally { await client.close(); }
}

test("canvas_comments_list shows a planner neither a never-sent comment nor an unsent follow-up", async () => {
  const { ctx, id } = await draftFixture();
  const planner: Ctx = { ...ctx, env: { ...ctx.env, CLAUDECODE: "1" } };
  const got = await listThrough(planner, { id });
  expect(got.isError).toBeFalsy();
  const text = JSON.stringify(got);
  expect(got.structuredContent.threads).toHaveLength(1);
  expect(text).toContain("SENT-COMMENT");
  expect(text).not.toContain("NEVER-SENT-DRAFT");
  expect(text).not.toContain("UNSENT-FOLLOW-UP");
});

test("canvas_comments_list shows a grant executor neither a never-sent comment nor an unsent follow-up", async () => {
  const { ctx, id, task } = await draftFixture();
  registerWork(ctx, task.id, { allowDelegation: true });
  const server = startServer(() => ctx, { port: 0, listener: false, pumpMs: 0 });
  try {
    const grant: Ctx = { ...ctx, env: { ...ctx.env, PACER_WORK_GRANT: issueWorkGrant(ctx, task.id, 1), PACER_PORT: String(server.port) } };
    const got = await listThrough(grant, { id });
    expect(got.isError).toBeFalsy();
    const text = JSON.stringify(got);
    expect(got.structuredContent.threads).toHaveLength(1);
    expect(text).toContain("SENT-COMMENT");
    expect(text).not.toContain("NEVER-SENT-DRAFT");
    expect(text).not.toContain("UNSENT-FOLLOW-UP");
  } finally { await server.stop(); }
});

test("canvas_board_screenshot asks the service, from a planner and from a grant", async () => {
  const { call, id, ctx } = await setup();
  expect((await call("canvas_board_screenshot", { id, board: "a", width: 10 })).structuredContent).toEqual({ error: "Give width and height together." });
  expect((await call("canvas_board_screenshot", { id, board: "a" })).structuredContent).toEqual({ error: "This operation requires a running service" });
  const grant = fakeCtx({ env: { PACER_WORK_GRANT: "grant-token" } });
  const asked: unknown[] = [];
  const server = Bun.serve({ hostname: "127.0.0.1", port: 0, async fetch(req) {
    const { pathname } = new URL(req.url);
    if (pathname === "/health") return new Response("ok", { headers: { "x-pacer": "1" } });
    asked.push([req.headers.get("authorization"), pathname, await req.json()]);
    return Response.json({ result: { path: "/shots/a.png", width: 390, height: 844 } });
  } });
  try {
    for (const c of [ctx, grant]) { mkdirSync(c.pacerHome, { recursive: true }); writeFileSync(join(c.pacerHome, "token"), "operator"); c.env.PACER_PORT = String(server.port); }
    const [ct, st] = InMemoryTransport.createLinkedPair(), other = new Client({ name: "test", version: "0.0.1" });
    await createMcpServer(() => grant).connect(st);
    await other.connect(ct);
    const args = { id, board: "a", width: 390, height: 844, theme: "dark" }, shot = { path: "/shots/a.png", width: 390, height: 844 };
    expect((await call("canvas_board_screenshot", args)).structuredContent).toEqual(shot);
    expect((await other.callTool({ name: "canvas_board_screenshot", arguments: args }) as Reply).structuredContent).toEqual(shot);
    const sent = { id, board: "a", viewport: { w: 390, h: 844 }, theme: "dark" };
    expect(asked).toEqual([["Bearer operator", "/v3/ops/canvas.board.screenshot", sent], ["Bearer grant-token", "/v3/ops/canvas.board.screenshot", sent]]);
  } finally { server.stop(true); }
});
