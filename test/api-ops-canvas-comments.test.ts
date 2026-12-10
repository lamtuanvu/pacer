import { expect, test } from "bun:test";
import { mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { eventsSince } from "../src/api/events";
import { assertCallerCanInvoke } from "../src/api/caller-policy";
import { handleV2 } from "../src/api/http";
import { callOp } from "../src/api/ops";
import { helloBody } from "../src/api/protocol";
import { v2Hello } from "../src/api/v2-compat";
import { ATTACH_STALE_S, attach, type Attachment, type PublicAttachment } from "../src/canvas/attach";
import { addThread, getThread, replyThread, setDelivery, THREAD_COMMENT_LIMIT, type Thread } from "../src/canvas/comments";
import type { Batch } from "../src/canvas/deliver";
import { canvasDeliveryTick, publishThreads } from "../src/canvas/publish";
import type { ProjectState } from "../src/canvas/scan";
import { canvasDatabase, listRevisions, recordApproval } from "../src/canvas/store";
import { inbox, markRead } from "../src/messaging/store";
import { outboxPath } from "../src/link/paths";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";

const HUMAN = { participant: "human" };
const entry = (id: string) => ({ id, file: `${id}.html`, title: id, x: 0, y: 0, w: 400, h: 300, status: "draft" });
const at = (o: Record<string, unknown> = {}) => ({ board: "a", view: "base", file: "a.html", selector: "h1", boardX: 1, boardY: 2, ...o });
const call = <T = any>(ctx: Ctx, name: string, params: Record<string, unknown>, deps = {}) => callOp(ctx, name, params, deps) as Promise<T>;
const rejects = async (p: Promise<unknown>, code: string) => { await expect(p).rejects.toMatchObject({ code }); };
const events = (ctx: Ctx, type: string, after = 0) => eventsSince(ctx, after, 3).events.filter(e => e.type === type);
const seq = (ctx: Ctx) => eventsSince(ctx, 0, 3).last;

/** A git-less project in an executor's worktree (the executor's view is base) and another outside it. */
async function setup() {
  const ctx = fakeCtx();
  const make = async (root: string) => {
    mkdirSync(root, { recursive: true });
    writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [entry("a"), entry("b")] }));
    writeFileSync(join(root, "a.html"), "<h1>a</h1>");
    writeFileSync(join(root, "b.html"), "<h1>b</h1>");
    return (await call<ProjectState>(ctx, "canvas.project.open", { path: root }, HUMAN)).project.id;
  };
  const worktree = realpathSync(tmpDir());
  const root = join(worktree, "design");
  const id = await make(root);
  const outside = await make(join(realpathSync(tmpDir()), "design"));
  const t = createTask(ctx, { brief: { goal: "design", repo: worktree }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, t.id, x => { x.state = "running"; x.worktree = worktree; });
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: t.id } };
  const agent: Ctx = { ...ctx, env: { ...ctx.env, CLAUDECODE: "1" } };
  const session: Ctx = { ...ctx, env: { ...ctx.env, PACER_PLANNER_SESSION: "claude-code:s1" } };
  const add = async (text = "Make it blue", o = {}, project = id) => (await call<{ thread: Thread }>(ctx, "canvas.comment.add", { id: project, anchor: at(o), text }, HUMAN)).thread;
  return { ctx, executor, agent, session, id, outside, root, worktree, taskId: t.id, add };
}

test("only the person adds, sends, resolves and changes the send mode", async () => {
  const { ctx, executor, agent, id, add } = await setup();
  const thread = (await add()).id;
  const before = getThread(ctx, thread);
  const refused: [string, Record<string, unknown>][] = [
    ["canvas.comment.add", { id, anchor: at(), text: "x" }],
    ["canvas.comment.send", { id }],
    ["canvas.comment.send", { id, view: "base" }],
    ["canvas.comment.send", { id, threads: [thread] }],
    ["canvas.comment.send", { id, new_agent: true }],
    ["canvas.comment.setState", { thread, state: "resolved" }],
    ["canvas.comment.setState", { thread, state: "open" }],
    ["canvas.project.set", { id, send_mode: "immediate" }],
  ];
  for (const [name, params] of refused) {
    for (const c of [executor, agent, ctx]) await rejects(call(c, name, params), "not_allowed");
    // A planner or executor session stays itself whatever participant its client names.
    for (const c of [executor, agent]) await rejects(call(c, name, params, HUMAN), "not_allowed");
    expect(() => assertCallerCanInvoke(executor, name, params)).toThrow(/for the person/);
  }
  expect(getThread(ctx, thread)).toEqual(before);
  expect(canvasDatabase(ctx).query("SELECT * FROM canvas_batches").all()).toEqual([]);
});

test("an agent's reply in an immediate project sends nothing; the person's comments and replies are sent", async () => {
  const { ctx, agent, executor, id, add } = await setup();
  expect((await add()).delivery).toBe("draft");
  const set = await call<ProjectState>(ctx, "canvas.project.set", { id, send_mode: "immediate" }, HUMAN);
  expect(set.project.sendMode).toBe("immediate");
  expect((events(ctx, "canvas_project").at(-1)!.data as { send_mode?: string }).send_mode).toBe("immediate");
  const draft = addThread(ctx, id, at(), "older", "human").id;
  setDelivery(ctx, [draft], "delivered");
  replyThread(ctx, draft, "follow-up", "human");
  for (const c of [agent, executor]) expect((await call(c, "canvas.comment.reply", { thread: draft, text: "ok" })).batch).toBeUndefined();
  expect(getThread(ctx, draft)!.delivery).toBe("draft");
  const sent = await call(ctx, "canvas.comment.add", { id, anchor: at(), text: "now" }, HUMAN);
  expect(sent.thread.delivery).toBe("queued");
  expect(sent.batch).toMatchObject({ path: "queued", threadIds: [sent.thread.id] });
  expect((await call(ctx, "canvas.comment.reply", { thread: draft, text: "go" }, HUMAN)).batch.threadIds).toEqual([draft]);
  await call(ctx, "canvas.project.set", { id, send_mode: "batch" }, HUMAN);
  expect((await add()).delivery).toBe("draft");
});

test("each mutation publishes one canvas_comment event with the whole thread; they are v3 only", async () => {
  const { ctx, agent, id, add } = await setup();
  const rev = (await call<ProjectState>(ctx, "canvas.project.get", { id })).project.rev;
  let s = seq(ctx);
  const one = async (run: () => Promise<{ thread: Thread }>, want = (t: Thread): unknown => t) => {
    const { thread } = await run();
    const got = events(ctx, "canvas_comment", s);
    expect(got.map(e => e.data)).toEqual([want(thread) as never]);
    s = seq(ctx);
    return thread;
  };
  const thread = await one(() => call(ctx, "canvas.comment.add", { id, anchor: at(), text: "x" }, HUMAN), t => ({ id: t.id, projectId: id, state: "open", delivery: "draft", rev: 0 }));
  setDelivery(ctx, [thread.id], "delivered");
  await one(() => call(agent, "canvas.comment.reply", { thread: thread.id, text: "on it" }));
  const hash = listRevisions(ctx, id, "a.html")[0]!.hash;
  await one(() => call(agent, "canvas.comment.setState", { thread: thread.id, state: "addressed", revision: hash }));
  await one(() => call(ctx, "canvas.comment.setState", { thread: thread.id, state: "resolved" }, HUMAN));
  const second = (await add()).id;
  s = seq(ctx);
  await one(async () => ({ thread: (await call(ctx, "canvas.comment.send", { id }, HUMAN)).threads.find((t: Thread) => t.id === second) }));
  expect((await call<ProjectState>(ctx, "canvas.project.get", { id })).project.rev).toBe(rev);
  expect(eventsSince(ctx, 0, 2).events.filter(e => String(e.type).startsWith("canvas"))).toEqual([]);
  for (const e of ["canvas_comment", "canvas_attachment"]) {
    expect(helloBody().events).toContain(e);
    expect(v2Hello().events as string[]).not.toContain(e);
  }
});

test("repeated failing delivery ticks publish no event; a lost publish is retried by the tick", async () => {
  const { ctx, session, id, add } = await setup();
  const t = await add();
  const { batches } = await call<{ batches: Batch[] }>(ctx, "canvas.comment.send", { id }, HUMAN);
  expect(batches).toMatchObject([{ path: "queued", error: "No agent is attached." }]);
  const s = seq(ctx);
  for (let i = 0; i < 4; i++) { ctx.now += 15; await canvasDeliveryTick(ctx); }
  expect(seq(ctx)).toBe(s);
  // A tick that does move the thread publishes it once: here the attached session took its message.
  const { attachment } = await call<{ attachment: Attachment }>({ ...session, now: ctx.now }, "canvas.attach", { id });
  for (let i = 0; i < 2; i++) { ctx.now += 15; await canvasDeliveryTick(ctx); }
  expect(events(ctx, "canvas_comment", s)).toEqual([]);
  const [message] = inbox(ctx, attachment.participant, { unreadOnly: true });
  markRead(ctx, attachment.participant, [message!.id]);
  ctx.now += 15;
  await canvasDeliveryTick(ctx);
  expect(getThread(ctx, t.id)).toMatchObject({ delivery: "delivered", sentTo: attachment.participant });
  expect(events(ctx, "canvas_comment", s)).toHaveLength(1);
  // Written without publishing, as after a failed publish.
  setDelivery(ctx, [t.id], "read");
  await canvasDeliveryTick(ctx);
  await publishThreads(ctx);
  expect(events(ctx, "canvas_comment", s).map(e => (e.data as Thread).delivery)).toEqual(["delivered", "read"]);
});

test("addressed names a recorded revision of the thread's own board", async () => {
  const { ctx, agent, id, root, add } = await setup();
  const thread = (await add()).id;
  setDelivery(ctx, [thread], "delivered");
  replyThread(ctx, thread, "follow-up", "human");
  const set = (revision?: string) => call(agent, "canvas.comment.setState", { thread, state: "addressed", ...(revision ? { revision } : {}) });
  await rejects(set(), "invalid_input");
  await rejects(set("f".repeat(64)), "invalid_input");
  await rejects(set(listRevisions(ctx, id, "b.html")[0]!.hash), "invalid_input");
  await rejects(call(ctx, "canvas.comment.setState", { thread, state: "resolved", revision: "f".repeat(64) }, HUMAN), "invalid_input");
  // Content written just now counts: the operation scans first.
  writeFileSync(join(root, "a.html"), "<h1>blue</h1>");
  const hash = new Bun.CryptoHasher("sha256").update("<h1>blue</h1>").digest("hex");
  // The person's follow-up is not sent yet, so the thread stays in the next send.
  expect((await set(hash)).thread).toMatchObject({ state: "addressed", addressedBy: "external:claude-code", addressedRevision: hash, delivery: "draft" });
  await call(ctx, "canvas.comment.setState", { thread, state: "resolved" }, HUMAN);
  await rejects(set(hash), "not_allowed");
});

test("anchors are bounded and must name a board of the view; text and lists are bounded", async () => {
  const { ctx, id, add } = await setup();
  const bad = (anchor: unknown, code = "invalid_input", text = "x") => rejects(call(ctx, "canvas.comment.add", { id, anchor, text }, HUMAN), code);
  await bad(at({ selector: "x".repeat(513) }));
  await bad(at({ text: "x".repeat(201) }));
  await bad(at({ relX: 1.5 }));
  await bad(at({ boardX: Number.POSITIVE_INFINITY }));
  await bad(at({ file: "x".repeat(1025) }));
  await bad(at({ file: "b.html" }));
  await bad(at({ board: "nope" }), "not_found");
  await bad(at({ view: "task:t-x" }), "not_found");
  await bad(at(), "invalid_input", "x".repeat(4001));
  await bad(at(), "invalid_input", "   ");
  await rejects(call(ctx, "canvas.comment.send", { id, threads: Array(2001).fill("cth_aaaaaaaaaa") }, HUMAN), "invalid_input");
  const t = await add();
  for (let i = 1; i < THREAD_COMMENT_LIMIT; i++) replyThread(ctx, t.id, "r", "human");
  await rejects(call(ctx, "canvas.comment.reply", { thread: t.id, text: "more" }, HUMAN), "too_large");
  const u = await add(), v = await add();
  const page = await call(ctx, "canvas.comment.list", { id, limit: 2 }, HUMAN);
  expect([page.threads.map((x: Thread) => x.id), page.more]).toEqual([[t.id, u.id], true]);
  const rest = await call(ctx, "canvas.comment.list", { id, after: u.id }, HUMAN);
  expect([rest.threads.map((x: Thread) => x.id), rest.more]).toEqual([[v.id], false]);
});

test("attach takes the caller's identity, returns a lease, and shows without it", async () => {
  const { ctx, executor, agent, id, taskId } = await setup();
  await rejects(call(ctx, "canvas.attach", { id }, HUMAN), "not_allowed");
  await rejects(call(ctx, "canvas.attach", { id, view: "task:t-none" }), "not_found");
  await rejects(call(executor, "canvas.attach", { id, view: `task:${taskId}` }), "not_allowed");
  const { attachment: task } = await call<{ attachment: Attachment }>(executor, "canvas.attach", { id });
  expect(task).toMatchObject({ kind: "task", ref: taskId, view: "base", participant: `task:${taskId}` });
  await expect(call(agent, "canvas.attach", { id })).rejects.toMatchObject({ code: "conflict", message: expect.stringContaining(taskId) });
  // A lease is worth nothing to another kind of caller.
  await rejects(call(agent, "canvas.attach", { id, lease: task.lease }), "not_allowed");
  await rejects(call(agent, "canvas.detach", { id, lease: task.lease }), "not_allowed");
  expect((await call(executor, "canvas.attach", { id, lease: task.lease })).attachment.lease).toBe(task.lease);
  ctx.now += ATTACH_STALE_S;
  agent.now = ctx.now;
  const { attachment: session } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  expect(session).toMatchObject({ kind: "session", participant: "external:claude-code", hookFamily: "claude-code" });
  expect(await call(executor, "canvas.detach", { id, lease: task.lease })).toEqual({ detached: false });
  const got = await call<{ attachments: PublicAttachment[] }>(ctx, "canvas.project.get", { id });
  expect(got.attachments).toMatchObject([{ view: "base", participant: "external:claude-code", waiting: false, stale: false }]);
  expect((events(ctx, "canvas_attachment").at(-1)!.data as PublicAttachment)).toMatchObject({ view: "base", participant: "external:claude-code" });
  expect(await call(agent, "canvas.detach", { id, lease: session.lease })).toEqual({ detached: true });
  expect(events(ctx, "canvas_attachment").at(-1)!.data).toEqual({ id: `${id}/base`, removed: true });
  const token = (await call<ProjectState>(ctx, "canvas.project.get", { id })).project.token;
  const outbox = readFileSync(outboxPath(ctx), "utf8");
  for (const secret of [task.lease, session.lease, token, "canvas-preview"]) expect(outbox).not.toContain(secret);
});

test("wait is for the attached caller, returns when a send delivers, and clears waiting", async () => {
  const { ctx, executor, agent, id, add } = await setup();
  await rejects(call(agent, "canvas.comment.wait", { id, lease: "cat_aaaaaaaaaa", timeout_s: 1 }), "not_allowed");
  await rejects(call(agent, "canvas.comment.wait", { id, timeout_s: 1 }), "invalid_input");
  const { attachment: a } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  await rejects(call(agent, "canvas.comment.wait", { id, lease: a.lease, timeout_s: 3001 }), "invalid_input");
  await rejects(call(executor, "canvas.comment.wait", { id, lease: a.lease, timeout_s: 1 }), "not_allowed");
  await rejects(call(ctx, "canvas.comment.wait", { id, lease: a.lease, timeout_s: 1 }, HUMAN), "not_allowed");
  await rejects(call(agent, "canvas.comment.wait", { id, lease: a.lease, view: "checkout:x", timeout_s: 1 }), "not_allowed");
  const t = await add();
  const waiting = call(agent, "canvas.comment.wait", { id, lease: a.lease, timeout_s: 20 });
  await Bun.sleep(100);
  expect((events(ctx, "canvas_attachment").at(-1)!.data as PublicAttachment).waiting).toBe(true);
  const started = Date.now();
  const { batches } = await call<{ batches: Batch[] }>(ctx, "canvas.comment.send", { id }, HUMAN);
  expect(batches).toMatchObject([{ path: "queued", target: "external:claude-code" }]);
  const got = await waiting;
  expect(Date.now() - started).toBeLessThan(5000);
  expect(got).toMatchObject({ participant: "external:claude-code", timedOut: false, threads: [{ id: t.id, delivery: "queued" }] });
  expect(inbox(ctx, "external:claude-code")).toEqual([]);
  const last = events(ctx, "canvas_attachment").at(-1)!.data as PublicAttachment;
  expect([last.waiting, last.waitingUntil]).toEqual([false, null]);
  expect(await call(agent, "canvas.comment.wait", { id, lease: a.lease, confirm: got.hand_over, timeout_s: 1 })).toEqual({ participant: "external:claude-code", threads: [], hand_over: null, timedOut: true });
  expect(getThread(ctx, t.id)!.delivery).toBe("read");
});

test("a wait returns when the person approves a board of the agent's view, and names it", async () => {
  const { ctx, agent, id } = await setup();
  const { attachment: a } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  // Approved before the wait: not news to this wait.
  recordApproval(ctx, id, "b", "0".repeat(64));
  const waiting = call(agent, "canvas.comment.wait", { id, lease: a.lease, timeout_s: 20 });
  await Bun.sleep(200);
  const started = Date.now();
  recordApproval(ctx, id, "a", "1".repeat(64));
  const got = await waiting;
  expect(Date.now() - started).toBeLessThan(5000);
  expect(got).toEqual({ participant: "external:claude-code", threads: [], hand_over: null, approved: ["a"], timedOut: false });
  // Nothing new: the next wait times out as before.
  expect(await call(agent, "canvas.comment.wait", { id, lease: a.lease, timeout_s: 1 })).toMatchObject({ timedOut: true });
});

test("a generic session takes comments queued before it waits; its lease does not work for another participant", async () => {
  const { ctx, agent, session, id, add } = await setup();
  const t = await add();
  await call(ctx, "canvas.comment.send", { id }, HUMAN);
  const { attachment: a } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  await canvasDeliveryTick(ctx);
  expect(getThread(ctx, t.id)!.delivery).toBe("queued");
  for (const [c, lease] of [[agent, "cat_aaaaaaaaaa"], [session, a.lease], [ctx, a.lease]] as const)
    await rejects(call(c, "canvas.comment.wait", { id, lease, timeout_s: 1 }), "not_allowed");
  expect(getThread(ctx, t.id)!.delivery).toBe("queued");
  const s = seq(ctx);
  const wait = (o = {}, lease = a.lease) => call(agent, "canvas.comment.wait", { id, lease, timeout_s: 1, ...o });
  // The first result may never arrive: without a confirm the same comments come back.
  const lost = await wait(), got = await wait();
  expect(got).toMatchObject({ timedOut: false, threads: [{ id: t.id }] });
  expect(got).toEqual(lost);
  expect(events(ctx, "canvas_comment", s)).toEqual([]);
  // A second batch stays due when only the first hand-over is confirmed.
  const u = await add();
  await call(ctx, "canvas.comment.send", { id }, HUMAN);
  const s2 = seq(ctx);
  const next = await wait({ confirm: got.hand_over });
  expect(next.threads.map((x: Thread) => x.id)).toEqual([u.id]);
  expect(events(ctx, "canvas_comment", s2).map(e => [(e.data as Thread).id, (e.data as Thread).delivery])).toEqual([[t.id, "read"]]);
  await rejects(wait({ confirm: "nonsense" }), "invalid_input");
});

test("a confirm from another lease settles nothing", async () => {
  const { ctx, agent, session, id, add } = await setup();
  const t = await add();
  await call(ctx, "canvas.comment.send", { id }, HUMAN);
  const { attachment: a } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  const got = await call(agent, "canvas.comment.wait", { id, lease: a.lease, timeout_s: 1 });
  const queued = () => expect(getThread(ctx, t.id)!.delivery).toBe("queued");
  // No lease, a wrong one, or the right one from another participant.
  for (const [c, o] of [[agent, {}], [agent, { lease: "cat_aaaaaaaaaa" }], [session, { lease: a.lease }]] as const) {
    await call(c, "canvas.comment.list", { id, ...o });
    await call(c, "canvas.comment.reply", { thread: t.id, text: "ok", ...o });
    queued();
  }
  await rejects(call(session, "canvas.comment.wait", { id, lease: a.lease, confirm: got.hand_over, timeout_s: 1 }), "not_allowed");
  queued();
  // The view's next holder was not handed them yet, so the old hand-over id is worth nothing to it.
  await call(agent, "canvas.detach", { id, lease: a.lease });
  const { attachment: b } = await call<{ attachment: Attachment }>(session, "canvas.attach", { id });
  const again = await call(session, "canvas.comment.wait", { id, lease: b.lease, confirm: got.hand_over, timeout_s: 1 });
  expect(again.threads.map((x: Thread) => x.id)).toEqual([t.id]);
  queued();
});

test("listing or answering with the lease confirms just those threads", async () => {
  const { ctx, agent, id, add } = await setup();
  const listed = await add("x"), answered = await add("y", { board: "b", file: "b.html" }), rest = await add("z", { board: "b", file: "b.html" });
  await call(ctx, "canvas.comment.send", { id }, HUMAN);
  const { attachment: { lease } } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  const states = () => [listed, answered, rest].map(t => getThread(ctx, t.id)!.delivery);
  // Not handed over yet: the lease alone settles nothing.
  await call(agent, "canvas.comment.list", { id, lease });
  expect(states()).toEqual(["queued", "queued", "queued"]);
  await call(agent, "canvas.comment.wait", { id, lease, timeout_s: 1 });
  const s = seq(ctx);
  expect((await call(agent, "canvas.comment.list", { id, lease, board: "a" })).threads).toMatchObject([{ id: listed.id, delivery: "read" }]);
  expect((await call(agent, "canvas.comment.reply", { thread: answered.id, text: "ok", lease })).thread.delivery).toBe("read");
  expect(states()).toEqual(["read", "read", "queued"]);
  expect(events(ctx, "canvas_comment", s).map(e => (e.data as Thread).id)).toEqual([listed.id, answered.id]);
  expect((await call(agent, "canvas.comment.wait", { id, lease, timeout_s: 1 })).threads.map((x: Thread) => x.id)).toEqual([rest.id]);
});

test("a session with its own inbox gets the comments once: the wait withdraws the message", async () => {
  const { ctx, session, id, add } = await setup();
  const t = await add();
  const { attachment: a } = await call<{ attachment: Attachment }>(session, "canvas.attach", { id });
  await call(ctx, "canvas.comment.send", { id }, HUMAN);
  expect(inbox(ctx, a.participant, { unreadOnly: true })).toHaveLength(1);
  expect((await call(session, "canvas.comment.wait", { id, lease: a.lease, timeout_s: 5 })).threads.map((x: Thread) => x.id)).toEqual([t.id]);
  expect(inbox(ctx, a.participant, { unreadOnly: true })).toEqual([]);
});

test("the lease appears only in the attach reply", async () => {
  const { ctx, agent, session, executor, id, add } = await setup();
  const t = await add();
  const { attachment: { lease } } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  const seen: unknown[] = [];
  for (const c of [session, executor]) {
    await call(c, "canvas.attach", { id }).catch(e => seen.push({ code: e.code, message: e.message, hint: e.hint, data: e.data }));
    for (const name of ["canvas.project.get", "canvas.project.list", "canvas.board.list", "canvas.comment.list"]) seen.push(await call(c, name, name === "canvas.project.list" ? {} : { id }));
    seen.push(await call(c, "canvas.detach", { id, lease: "cat_aaaaaaaaaa" }));
  }
  expect(seen.filter(x => (x as { code?: string }).code === "conflict")).toHaveLength(2);
  seen.push(await call(ctx, "canvas.comment.send", { id }, HUMAN));
  seen.push(await call(agent, "canvas.comment.wait", { id, lease, timeout_s: 5 }));
  seen.push(await call(agent, "canvas.comment.reply", { thread: t.id, text: "ok", lease }));
  seen.push(await call(agent, "canvas.comment.list", { id, lease }));
  seen.push(eventsSince(ctx, 0, 3).events);
  expect(JSON.stringify(seen)).not.toContain(lease);
  expect(JSON.stringify(seen)).toContain("canvas_attachment");
  expect(readFileSync(outboxPath(ctx), "utf8")).not.toContain(lease);
});

test("a wait whose client goes away stops, clears waiting and is handed nothing", async () => {
  const { ctx, agent, id, add } = await setup();
  const { attachment: { lease } } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  const t = await add();
  const handed = () => canvasDatabase(ctx).query<{ handed_to: string | null }, []>("SELECT handed_to FROM canvas_batches").all().map(b => b.handed_to);
  const waitingUntil = () => canvasDatabase(ctx).query<{ waiting_until: number | null }, []>("SELECT waiting_until FROM canvas_attachments").get()!.waiting_until;
  let ended: Promise<Response> | undefined;
  const server = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch: req => ended = handleV2(req, { getCtx: () => agent }) });
  try {
    const client = new AbortController();
    const gone = fetch(`http://127.0.0.1:${server.port}/v3/ops/canvas.comment.wait`, { method: "POST", body: JSON.stringify({ id, lease, timeout_s: 60 }), signal: client.signal }).catch(() => "gone");
    for (let i = 0; i < 100 && waitingUntil() === null; i++) await Bun.sleep(20);
    expect(waitingUntil()).not.toBeNull();
    client.abort();
    expect(await gone).toBe("gone");
    expect((await ended!).status).toBe(409);
    expect(waitingUntil()).toBeNull();
    expect((events(ctx, "canvas_attachment").at(-1)!.data as PublicAttachment).waiting).toBe(false);
    await call(ctx, "canvas.comment.send", { id }, HUMAN);
    await Bun.sleep(700);
    expect(handed()).toEqual([null]);
    // Comments already queued are not handed to a call aborted before it read them.
    const aborted = { ...agent, operation: { signal: AbortSignal.abort() } };
    await rejects(call(aborted, "canvas.comment.wait", { id, lease, timeout_s: 60 }), "conflict");
    expect([handed(), waitingUntil()]).toEqual([[null], null]);
    expect((await call(agent, "canvas.comment.wait", { id, lease, timeout_s: 1 })).threads.map((x: Thread) => x.id)).toEqual([t.id]);
  } finally { server.stop(true); }
});

test("a wait ends without consuming comments when its project closes or its lease is replaced", async () => {
  const { agent, ctx, id, add } = await setup();
  const { attachment: a } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  const t = await add();
  const waitWith = (lease: string) => {
    const w = call(agent, "canvas.comment.wait", { id, lease, timeout_s: 20 });
    w.catch(() => {}); // Bun's `rejects` would block what comes after it.
    return w;
  };
  const replaced = waitWith(a.lease);
  canvasDatabase(ctx).query("UPDATE canvas_attachments SET lease = 'cat_zzzzzzzzzz'").run();
  await call(ctx, "canvas.comment.send", { id }, HUMAN);
  await rejects(replaced, "not_allowed");
  expect(getThread(ctx, t.id)!.delivery).toBe("queued");
  const { hand_over } = await call(agent, "canvas.comment.wait", { id, lease: "cat_zzzzzzzzzz", timeout_s: 5 });
  await call(agent, "canvas.comment.wait", { id, lease: "cat_zzzzzzzzzz", confirm: hand_over, timeout_s: 1 });
  await call(ctx, "canvas.comment.reply", { thread: t.id, text: "again" }, HUMAN);
  const waiting = waitWith("cat_zzzzzzzzzz");
  await call(ctx, "canvas.project.close", { id }, HUMAN);
  await rejects(waiting, "not_found");
  expect(getThread(ctx, t.id)!.delivery).toBe("draft");
});

test("list marks read only what was delivered to the caller", async () => {
  const { ctx, agent, executor, id, taskId, add } = await setup();
  const mine = await add(), theirs = await add();
  const { attachment: a } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  setDelivery(ctx, [mine.id], "delivered", { sentTo: a.participant });
  setDelivery(ctx, [theirs.id], "delivered", { sentTo: `task:${taskId}` });
  const states = (r: { threads: Thread[] }) => r.threads.map(t => t.delivery);
  expect(states(await call(ctx, "canvas.comment.list", { id }, HUMAN))).toEqual(["delivered", "delivered"]);
  // Another session of the same agent, without the lease, reads but marks nothing.
  expect(states(await call(agent, "canvas.comment.list", { id }))).toEqual(["delivered", "delivered"]);
  expect(states(await call(executor, "canvas.comment.list", { id, lease: a.lease }))).toEqual(["delivered", "read"]);
  const s = seq(ctx);
  expect(states(await call(agent, "canvas.comment.list", { id, lease: a.lease, delivery: "delivered" }))).toEqual(["read"]);
  expect(events(ctx, "canvas_comment", s)).toHaveLength(1);
});

test("an executor reaches only its own project's base and own-view threads", async () => {
  const { ctx, executor, agent, id, outside, worktree, taskId, add } = await setup();
  const far = await add("far", {}, outside);
  const sibling = addThread(ctx, id, at({ view: "task:t-20261010-000000-abcd" }), "sibling", "human");
  const base = await add(), own = addThread(ctx, id, at({ view: `task:${taskId}` }), "own", "human");
  setDelivery(ctx, [far.id, sibling.id, base.id, own.id], "delivered");
  const ids = (r: { threads: Thread[] }) => r.threads.map(t => t.id);
  expect(ids(await call(executor, "canvas.comment.list", { id }))).toEqual([base.id, own.id]);
  await rejects(call(executor, "canvas.comment.list", { id: outside }), "not_allowed");
  await rejects(call(executor, "canvas.attach", { id: outside }), "not_allowed");
  await rejects(call(executor, "canvas.comment.wait", { id: outside, lease: "cat_aaaaaaaaaa" }), "not_allowed");
  for (const [thread, code] of [[far.id, "not_allowed"], [sibling.id, "not_found"]] as const) {
    for (const [name, params] of [["canvas.comment.reply", { thread, text: "x" }], ["canvas.comment.setState", { thread, state: "addressed", revision: "f".repeat(64) }]] as const) {
      await rejects(call(executor, name, params), code);
      expect(() => assertCallerCanInvoke(executor, name, params)).toThrow();
    }
  }
  for (const t of [base, own]) expect((await call(executor, "canvas.comment.reply", { thread: t.id, text: "ok" })).thread.comments.at(-1).author).toBe(`task:${taskId}`);
  await call(executor, "canvas.project.export", { id, out: join(worktree, "out") });
  expect((JSON.parse(readFileSync(join(worktree, "out", "comments.json"), "utf8")) as { threads: Thread[] }).threads.map(t => t.id)).toEqual([base.id, own.id]);
  expect(ids(await call(agent, "canvas.comment.list", { id }))).toHaveLength(3);
});

test("an executor working on its own copy does not answer base threads another agent holds", async () => {
  const ctx = fakeCtx();
  const main = realpathSync(tmpDir()), wt = join(realpathSync(tmpDir()), "wt");
  const git = (...args: string[]) => expect(Bun.spawnSync(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", ...args], { cwd: main }).exitCode).toBe(0);
  git("init", "-q", "-b", "main");
  mkdirSync(join(main, "design"));
  writeFileSync(join(main, "design", "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [entry("a")] }));
  writeFileSync(join(main, "design", "a.html"), "<h1>a</h1>");
  git("add", "."); git("commit", "-qm", "x"); git("worktree", "add", "-q", wt);
  const { project: { id } } = await call<ProjectState>(ctx, "canvas.project.open", { path: join(main, "design") }, HUMAN);
  const t = createTask(ctx, { brief: { goal: "x", repo: main }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, t.id, x => { x.state = "running"; x.worktree = wt; });
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: t.id } };
  const { thread } = await call<{ thread: Thread }>(ctx, "canvas.comment.add", { id, anchor: at(), text: "x" }, HUMAN);
  const reply = () => call(executor, "canvas.comment.reply", { thread: thread.id, text: "ok" });
  setDelivery(ctx, [thread.id], "delivered");
  await reply();
  await call({ ...ctx, env: { ...ctx.env, CLAUDECODE: "1" } }, "canvas.attach", { id });
  await rejects(reply(), "not_allowed");
  // Sent to this task: its own again.
  setDelivery(ctx, [thread.id], "delivered", { sentTo: `task:${t.id}` });
  await reply();
  expect((await call<{ attachment: Attachment }>(executor, "canvas.attach", { id })).attachment.view).toBe(`task:${t.id}`);
  await rejects(call(executor, "canvas.attach", { id, view: "base" }), "not_allowed");
});

test("a closed project refuses every comment and attachment operation", async () => {
  const { ctx, agent, id, add } = await setup();
  const thread = (await add()).id;
  const { attachment: { lease } } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  await call(ctx, "canvas.project.close", { id }, HUMAN);
  for (const [name, params] of [
    ["canvas.comment.list", { id }], ["canvas.comment.add", { id, anchor: at(), text: "x" }], ["canvas.comment.send", { id }], ["canvas.project.set", { id, send_mode: "batch" }],
    ["canvas.comment.reply", { thread, text: "x" }], ["canvas.comment.setState", { thread, state: "resolved" }],
  ] as [string, Record<string, unknown>][]) await rejects(call(ctx, name, params, HUMAN), "not_found");
  for (const [name, params] of [["canvas.attach", { id }], ["canvas.detach", { id, lease }], ["canvas.comment.wait", { id, lease, timeout_s: 1 }]] as [string, Record<string, unknown>][])
    await rejects(call(agent, name, params), "not_found");
});

test("send: defaults to unresolved drafts, one view for a new agent, and nothing to send is a conflict", async () => {
  const { ctx, id, add } = await setup();
  await rejects(call(ctx, "canvas.comment.send", { id }, HUMAN), "conflict");
  const resolved = await add(), open = await add();
  await call(ctx, "canvas.comment.setState", { thread: resolved.id, state: "resolved" }, HUMAN);
  const elsewhere = addThread(ctx, id, at({ view: "checkout:side" }), "x", "human");
  await rejects(call(ctx, "canvas.comment.send", { id, new_agent: true }, HUMAN), "invalid_input");
  await rejects(call(ctx, "canvas.comment.send", { id, view: "base", threads: [elsewhere.id] }, HUMAN), "invalid_input");
  await rejects(call(ctx, "canvas.comment.send", { id, threads: ["cth_aaaaaaaaaa"] }, HUMAN), "not_found");
  const sent = await call<{ batches: Batch[]; threads: Thread[] }>(ctx, "canvas.comment.send", { id, view: "base" }, HUMAN);
  expect(sent.batches.map(b => b.threadIds)).toEqual([[open.id]]);
  expect(sent.threads).toMatchObject([{ id: open.id, delivery: "queued" }]);
});

test("agents never see or act on unsent comments, and events do not carry them", async () => {
  const { ctx, agent, executor, id, worktree, add } = await setup();
  const t = await add("never sent words");
  const list = async (c: Ctx, deps = {}) => (await call<{ threads: Thread[] }>(c, "canvas.comment.list", { id }, deps)).threads;
  const hash = listRevisions(ctx, id, "a.html")[0]!.hash;
  // `ctx` without a participant is a bearer client: not the person either.
  for (const c of [agent, executor, ctx]) {
    expect(await list(c)).toEqual([]);
    await rejects(call(c, "canvas.comment.reply", { thread: t.id, text: "x" }), "not_found");
    await rejects(call(c, "canvas.comment.setState", { thread: t.id, state: "addressed", revision: hash }), "not_found");
  }
  expect((await list(ctx, HUMAN))[0]!.comments).toMatchObject([{ text: "never sent words", unsent: true }]);
  const comments = async (c: Ctx, out: string, deps = {}) => {
    await call(c, "canvas.project.export", { id, out: join(worktree, out) }, deps);
    return readFileSync(join(worktree, out, "comments.json"), "utf8");
  };
  expect(await comments(executor, "o1")).not.toContain("never sent words");
  expect(await comments(ctx, "o2", HUMAN)).toContain("never sent words");
  expect(readFileSync(outboxPath(ctx), "utf8")).not.toContain("never sent words");
  expect(events(ctx, "canvas_comment").at(-1)!.data).toEqual({ id: t.id, projectId: id, state: "open", delivery: "draft", rev: 0 } as never);

  await call(ctx, "canvas.comment.send", { id }, HUMAN);
  expect((await list(agent))[0]!.comments.map(c => c.text)).toEqual(["never sent words"]);
  expect((events(ctx, "canvas_comment").at(-1)!.data as Thread).comments).toHaveLength(1);
  await call(ctx, "canvas.comment.reply", { thread: t.id, text: "half a thought" }, HUMAN);
  const texts = (x: Thread) => x.comments.map(c => c.text);
  for (const c of [agent, executor]) expect((await list(c)).map(texts)).toEqual([["never sent words"]]);
  const replied = await call(agent, "canvas.comment.reply", { thread: t.id, text: "ok" });
  expect(texts(replied.thread)).toEqual(["never sent words", "ok"]);
  expect(texts((await call(agent, "canvas.comment.setState", { thread: t.id, state: "addressed", revision: hash })).thread)).toEqual(["never sent words", "ok"]);
  expect(readFileSync(outboxPath(ctx), "utf8")).not.toContain("half a thought");
  expect(events(ctx, "canvas_comment").at(-1)!.data).toMatchObject({ unsent: 1, comments: [{}, {}] });
  expect(await comments(executor, "o3")).not.toContain("half a thought");
  expect(texts((await list(ctx, HUMAN))[0]!)).toEqual(["never sent words", "half a thought", "ok"]);
  await call(ctx, "canvas.comment.send", { id }, HUMAN);
  expect(texts((await list(agent))[0]!)).toHaveLength(3);
  expect(events(ctx, "canvas_comment").at(-1)!.data).not.toHaveProperty("unsent");
});

test("a task's reply and list confirm its hand-over without the lease; another task's do not", async () => {
  const { ctx, executor, id, worktree, add } = await setup();
  const a = await add("x"), b = await add("y", { board: "b", file: "b.html" });
  const { attachment: { lease } } = await call<{ attachment: Attachment }>(executor, "canvas.attach", { id });
  await call(ctx, "canvas.comment.reply", { thread: a.id, text: "more" }, HUMAN);
  // Queued without a delivery attempt: the holder is a task, which a send would resume.
  canvasDatabase(ctx).query("INSERT INTO canvas_batches(id, project_id, view, thread_ids, sender, state, at) VALUES('cbt_aaaaaaaaaa', ?, 'base', ?, 'human', 'queued', ?)").run(id, JSON.stringify([a.id, b.id]), ctx.now);
  setDelivery(ctx, [a.id, b.id], "queued", { batch: "cbt_aaaaaaaaaa" });
  expect((await call(executor, "canvas.comment.wait", { id, lease, timeout_s: 1 })).threads).toHaveLength(2);
  const other = createTask(ctx, { brief: { goal: "other", repo: worktree }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, other.id, x => { x.state = "running"; x.worktree = worktree; });
  await call({ ...executor, env: { ...executor.env, PACER_TASK_ID: other.id } }, "canvas.comment.list", { id });
  const states = () => [a, b].map(t => getThread(ctx, t.id)!.delivery);
  expect(states()).toEqual(["queued", "queued"]);
  await call(executor, "canvas.comment.reply", { thread: a.id, text: "ok" });
  expect(states()).toEqual(["read", "queued"]);
  await call(executor, "canvas.comment.list", { id });
  expect(states()).toEqual(["read", "read"]);
  expect(await call(executor, "canvas.comment.wait", { id, lease, timeout_s: 1 })).toMatchObject({ timedOut: true });
});

test("a wait takes the null hand_over of a timed-out wait back", async () => {
  const { agent, id } = await setup();
  const { attachment: { lease } } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  const { hand_over } = await call(agent, "canvas.comment.wait", { id, lease, timeout_s: 1 });
  expect(hand_over).toBeNull();
  expect(await call(agent, "canvas.comment.wait", { id, lease, confirm: hand_over, timeout_s: 1 })).toMatchObject({ timedOut: true });
});

test("with two waits on one lease, waiting lasts until the last one ends", async () => {
  const { ctx, agent, id } = await setup();
  const { attachment: { lease } } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  const until = () => canvasDatabase(ctx).query<{ waiting_until: number | null }, []>("SELECT waiting_until FROM canvas_attachments").get()!.waiting_until;
  const wait = (timeout_s: number) => {
    const c = new AbortController();
    const done = call({ ...agent, operation: { signal: c.signal } }, "canvas.comment.wait", { id, lease, timeout_s }).catch(() => "ended");
    return { end: () => { c.abort(); return done; } };
  };
  for (const [first, second] of [[40, 50], [50, 40]] as const) {
    for (const newestFirst of [true, false]) {
      const older = wait(first);
      await Bun.sleep(50);
      const newer = wait(second);
      await Bun.sleep(50);
      const [one, two, left] = newestFirst ? [newer, older, first] : [older, newer, second];
      await one.end();
      expect(until()).toBe(ctx.now + left);
      expect((events(ctx, "canvas_attachment").at(-1)!.data as PublicAttachment).waitingUntil).toBe(until());
      await two.end();
      expect(until()).toBeNull();
    }
  }
});

test("N3: another session's list does not settle the holder's comments when the holder addresses the thread", async () => {
  // `ctx` is external:local and `agent` external:claude-code; every session of each shares that participant.
  for (const who of ["agent", "ctx"] as const) {
    const all = await setup(), { ctx, id, add } = all, holder = all[who];
    const t = await add("comment A");
    const { attachment: { lease } } = await call<{ attachment: Attachment }>(holder, "canvas.attach", { id });
    const wait = (o = {}) => call(holder, "canvas.comment.wait", { id, lease, timeout_s: 1, ...o });
    await call(ctx, "canvas.comment.send", { id }, HUMAN);
    const { hand_over: first } = await wait();
    await wait({ confirm: first });
    await call(ctx, "canvas.comment.reply", { thread: t.id, text: "comment B" }, HUMAN);
    await call(ctx, "canvas.comment.send", { id }, HUMAN);
    await call(holder, "canvas.comment.list", { id }); // another session: no lease
    const revision = listRevisions(ctx, id, "a.html")[0]!.hash;
    const { thread } = await call(holder, "canvas.comment.setState", { thread: t.id, state: "addressed", revision });
    expect(thread).toMatchObject({ state: "addressed", delivery: "queued" });
    const next = await wait({ confirm: first });
    expect(next.threads.map((x: Thread) => x.comments.filter(c => c.undelivered).map(c => c.text))).toEqual([["comment B"]]);
    // Addressed once it has it, then confirmed: addressed, and not handed over again.
    await call(holder, "canvas.comment.setState", { thread: t.id, state: "addressed", revision });
    expect((await wait({ confirm: next.hand_over })).threads).toEqual([]);
    expect(getThread(ctx, t.id)!.delivery).toBe("addressed");
    expect((events(ctx, "canvas_comment").at(-1)!.data as Thread).delivery).toBe("addressed");
  }
});

/** A project in a git repository, whose tasks work on their own copies. */
async function repository() {
  const ctx = fakeCtx(), main = realpathSync(tmpDir());
  const git = (...args: string[]) => expect(Bun.spawnSync(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", ...args], { cwd: main }).exitCode).toBe(0);
  git("init", "-q", "-b", "main");
  mkdirSync(join(main, "design"));
  writeFileSync(join(main, "design", "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [entry("a")] }));
  writeFileSync(join(main, "design", "a.html"), "<h1>a</h1>");
  git("add", "."); git("commit", "-qm", "x");
  const { project: { id } } = await call<ProjectState>(ctx, "canvas.project.open", { path: join(main, "design") }, HUMAN);
  const start = () => {
    const wt = join(realpathSync(tmpDir()), "wt");
    git("worktree", "add", "-q", "--detach", wt);
    const t = createTask(ctx, { brief: { goal: "x", repo: main }, kind: null, requestedExecutor: null, timeoutS: 600 });
    updateTask(ctx, t.id, x => { x.state = "running"; x.worktree = wt; });
    return { id: t.id, view: `task:${t.id}`, wt, ctx: { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: t.id } } as Ctx };
  };
  const add = async (view = "base") => (await call<{ thread: Thread }>(ctx, "canvas.comment.add", { id, anchor: at({ view }), text: "blue" }, HUMAN)).thread;
  return { ctx, id, git, start, add };
}

test("I4: the agent comments on another task's or checkout's view were sent to reads, answers and addresses them", async () => {
  for (const kind of ["task", "checkout"]) {
    const { ctx, id, git, start, add } = await repository();
    const old = start(), fresh = start(), other = start();
    let view = old.view;
    if (kind === "task") writeFileSync(join(old.wt, "design", "a.html"), "<h1>changed</h1>");
    else {
      const side = join(realpathSync(tmpDir()), "side");
      git("worktree", "add", "-q", "--detach", side);
      writeFileSync(join(side, "design", "a.html"), "<h1>side</h1>");
      await call(ctx, "canvas.project.open", { path: join(side, "design") }, HUMAN);
      view = (await call(ctx, "canvas.project.get", { id }, HUMAN)).views.find((v: { view: string }) => v.view.startsWith("checkout:")).view;
    }
    const thread = await add(view), later = await add(view);
    if (kind === "task") updateTask(ctx, old.id, x => { x.state = "done"; x.review = { accepted: true, kind: null, note: null, at: ctx.now }; });
    setDelivery(ctx, [thread.id], "delivered", { sentTo: fresh.view });
    setDelivery(ctx, [later.id], "delivered", { sentTo: "external:codex" });
    const listed = async (c: Ctx) => (await call<{ threads: Thread[] }>(c, "canvas.comment.list", { id })).threads.map(t => [t.id, t.delivery]);
    expect(await listed(fresh.ctx)).toEqual([[thread.id, "read"]]);
    expect(await listed(other.ctx)).toEqual([]);
    writeFileSync(join(fresh.wt, "design", "a.html"), "<h1>fixed</h1>");
    const revision = (await call(fresh.ctx, "canvas.board.get", { id, board: "a" })).hash;
    const calls: [string, Record<string, unknown>][] = [["canvas.comment.reply", { thread: thread.id, text: "done" }], ["canvas.comment.setState", { thread: thread.id, state: "addressed", revision }]];
    for (const [name, params] of calls) {
      assertCallerCanInvoke(fresh.ctx, name, params);
      await call(fresh.ctx, name, params);
      expect(() => assertCallerCanInvoke(other.ctx, name, params)).toThrow(/unknown comment thread/);
      await rejects(call(other.ctx, name, params), "not_found");
      await rejects(call(fresh.ctx, name, { ...params, thread: later.id }), "not_found");
    }
    expect(getThread(ctx, thread.id)).toMatchObject({ state: "addressed", addressedBy: fresh.view, addressedRevision: revision });
    // A retry continues its work.
    updateTask(ctx, other.id, x => { x.retryOf = fresh.id; });
    expect(await listed(other.ctx)).toEqual([[thread.id, "addressed"]]);
  }
});

test("I5: a task that asks for a board gets its own copy, so it addresses a thread with what it changed", async () => {
  const { ctx, id, start } = await repository(), task = start();
  const get = (c: Ctx, o = {}) => call(c, "canvas.board.get", { id, board: "a", ...o });
  const base = await get(task.ctx);
  expect(base.view).toBe("base"); // nothing changed yet
  writeFileSync(join(task.wt, "design", "a.html"), "<h1>FIXED</h1>");
  const own = await get(task.ctx);
  expect([own.view, own.hash === base.hash]).toEqual([task.view, false]);
  expect((await get(task.ctx, { view: "base" })).hash).toBe(base.hash);
  expect((await get(ctx)).hash).toBe(base.hash);
});

test("I1: a task's wait also returns comments on the other views pacer gave it, and confirms them", async () => {
  const { ctx, id, start, add } = await repository(), old = start(), task = start();
  writeFileSync(join(old.wt, "design", "a.html"), "<h1>changed</h1>");
  const lease = (await call<{ attachment: Attachment }>(task.ctx, "canvas.attach", { id })).attachment.lease;
  attach(ctx, id, "base", { kind: "task", ref: task.id, participant: task.view });
  attach(ctx, id, old.view, { kind: "task", ref: task.id, participant: task.view });
  const ids = [(await add()).id, (await add(old.view)).id];
  const waiting = call(task.ctx, "canvas.comment.wait", { id, lease, timeout_s: 10 });
  await Bun.sleep(100);
  await call(ctx, "canvas.comment.send", { id }, HUMAN);
  const got: string[] = [], first = await waiting;
  got.push(...first.threads.map((t: Thread) => t.id));
  if (got.length < 2) got.push(...(await call(task.ctx, "canvas.comment.wait", { id, lease, timeout_s: 5 })).threads.map((t: Thread) => t.id));
  expect([...new Set(got)].toSorted()).toEqual(ids.toSorted());
  const { hand_over } = await call(task.ctx, "canvas.comment.wait", { id, lease, timeout_s: 1 });
  // Handed over but not confirmed: it may answer them all the same.
  assertCallerCanInvoke(task.ctx, "canvas.comment.reply", { thread: ids[1], text: "ok" });
  expect(await call(task.ctx, "canvas.comment.wait", { id, lease, confirm: hand_over, timeout_s: 1 })).toMatchObject({ timedOut: true });
  expect(ids.map(t => getThread(ctx, t)!.delivery)).toEqual(["read", "read"]);
  await call(task.ctx, "canvas.comment.reply", { thread: ids[1]!, text: "ok" });
}, 20_000);

test("M3: one lease has only a few waits at once", async () => {
  const { agent, id } = await setup();
  const { attachment: { lease } } = await call<{ attachment: Attachment }>(agent, "canvas.attach", { id });
  const c = new AbortController();
  const wait = () => call({ ...agent, operation: { signal: c.signal } }, "canvas.comment.wait", { id, lease, timeout_s: 30 });
  const open = Array.from({ length: 4 }, () => wait().catch(() => "ended"));
  await Bun.sleep(50);
  await rejects(wait(), "conflict");
  c.abort();
  expect(await Promise.all(open)).toEqual(["ended", "ended", "ended", "ended"]);
  expect(await call(agent, "canvas.comment.wait", { id, lease, timeout_s: 1 })).toMatchObject({ timedOut: true });
});

test("Q1: a comment or reply retried with its request id is stored and sent once", async () => {
  const { ctx, agent, id } = await setup();
  const params = { id, anchor: at(), text: "Once", request_id: "req-0000-1" };
  const first = await call(ctx, "canvas.comment.add", params, HUMAN);
  const again = await call(ctx, "canvas.comment.add", params, HUMAN);
  expect(again.thread).toEqual(first.thread);
  const list = async () => (await call(ctx, "canvas.comment.list", { id }, HUMAN)).threads as Thread[];
  expect(await list()).toHaveLength(1);
  await rejects(call(ctx, "canvas.comment.add", { ...params, text: "Other" }, HUMAN), "conflict");
  await rejects(call(ctx, "canvas.comment.add", { ...params, anchor: at({ boardX: 9 }) }, HUMAN), "conflict");
  expect((await call(ctx, "canvas.comment.add", { ...params, request_id: "req-0000-2" }, HUMAN)).thread.id).not.toBe(first.thread.id);
  // Sent in between: the retry changes nothing, whatever revision it expected.
  const thread = first.thread.id, reply = { thread, text: "More", request_id: "req-0000-3", expect_rev: 0 };
  await call(ctx, "canvas.comment.reply", reply, HUMAN);
  await call(ctx, "canvas.comment.send", { id, threads: [thread] }, HUMAN);
  const sent = getThread(ctx, thread)!;
  expect((await call(ctx, "canvas.comment.reply", reply, HUMAN)).thread).toEqual(sent);
  await rejects(call(ctx, "canvas.comment.reply", { ...reply, text: "Different" }, HUMAN), "conflict");
  // Another author's id is another id.
  expect((await call(agent, "canvas.comment.reply", { thread, text: "ok", request_id: "req-0000-3" })).thread.comments).toHaveLength(3);
  // Sent as written: the retry does not send it again.
  await call(ctx, "canvas.project.set", { id, send_mode: "immediate" }, HUMAN);
  const now = { ...params, text: "Now", request_id: "req-0000-4" };
  const one = await call(ctx, "canvas.comment.add", now, HUMAN), two = await call(ctx, "canvas.comment.add", now, HUMAN);
  expect([two.thread.id, two.thread.rev]).toEqual([one.thread.id, one.thread.rev]);
  expect(canvasDatabase(ctx).query("SELECT COUNT(*) AS n FROM canvas_batches WHERE thread_ids LIKE ?").get(`%${one.thread.id}%`)).toEqual({ n: 1 });
});

test("N1: every draft of a project can be named in one send", async () => {
  const { ctx, id } = await setup();
  const threads = Array.from({ length: 201 }, (_, i) => addThread(ctx, id, at(), `c${i}`, "human").id);
  expect((await call<{ batches: Batch[] }>(ctx, "canvas.comment.send", { id, threads }, HUMAN)).batches[0]!.threadIds).toHaveLength(201);
});
