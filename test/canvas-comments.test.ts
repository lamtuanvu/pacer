import { expect, test } from "bun:test";
import { fakeCtx } from "./helpers";
import { closeProject, openProject, bumpProject, getProject, canvasDatabase } from "../src/canvas/store";
import {
  addThread, exportThreads, listThreads, replyThread, setDelivery, setThreadState, type Anchor,
} from "../src/canvas/comments";

const anchor = (board = "a"): Anchor => ({ board, view: "base", file: `${board}.html`, selector: "h1", boardX: 10, boardY: 20 });
const setup = () => {
  const ctx = fakeCtx();
  const project = openProject(ctx, { root: "/proj/a", repo: null, relPath: null, name: "A" });
  return { ctx, id: project.id };
};
const code = (fn: () => unknown): string | undefined => {
  try { fn(); } catch (e) { return (e as { code?: string }).code; }
  return undefined;
};

test("a new thread is open and draft, with ids and seconds timestamps", () => {
  const { ctx, id } = setup();
  const t = addThread(ctx, id, anchor(), "first", "human");
  expect(t.id).toMatch(/^cth_[a-z2-7]{10}$/);
  expect(t.comments[0]!.id).toMatch(/^ccm_[a-z2-7]{10}$/);
  expect([t.state, t.delivery, t.rev]).toEqual(["open", "draft", 0]);
  expect(t.createdAt).toBe(ctx.now);
  expect(t.anchor).toEqual(anchor());
  expect(t.comments.map(c => [c.author, c.text, c.at])).toEqual([["human", "first", ctx.now]]);
});

test("a reply appends and bumps the thread rev, not the project rev", () => {
  const { ctx, id } = setup();
  const t = addThread(ctx, id, anchor(), "first", "human");
  const r = replyThread(ctx, t.id, "second", "agent-1", 0);
  expect(r.rev).toBe(1);
  expect(r.comments.map(c => c.text)).toEqual(["first", "second"]);
  expect(getProject(ctx, id)!.rev).toBe(0);
});

test("addressed needs a revision; a stale expectRev conflicts", () => {
  const { ctx, id } = setup();
  const t = addThread(ctx, id, anchor(), "x", "human");
  expect(code(() => setThreadState(ctx, t.id, "addressed", "agent-1", {}))).toBe("invalid_input");
  const a = setThreadState(ctx, t.id, "addressed", "agent-1", { revision: "abc", expectRev: 0 });
  expect([a.state, a.addressedBy, a.addressedRevision, a.rev]).toEqual(["addressed", "agent-1", "abc", 1]);
  expect(code(() => setThreadState(ctx, t.id, "resolved", "human", { expectRev: 0 }))).toBe("conflict");
  expect(code(() => replyThread(ctx, t.id, "y", "human", 0))).toBe("conflict");
  const r = setThreadState(ctx, t.id, "resolved", "human", {});
  expect([r.state, r.addressedBy, r.addressedRevision]).toEqual(["resolved", undefined, undefined]);
});

test("text is limited to 4000 characters and must not be empty", () => {
  const { ctx, id } = setup();
  expect(code(() => addThread(ctx, id, anchor(), "x".repeat(4001), "human"))).toBe("invalid_input");
  expect(code(() => addThread(ctx, id, anchor(), "  ", "human"))).toBe("invalid_input");
  const t = addThread(ctx, id, anchor(), "x".repeat(4000), "human");
  expect(code(() => replyThread(ctx, t.id, "y".repeat(4001), "human"))).toBe("invalid_input");
  expect(code(() => addThread(ctx, "cnv_unknown000", anchor(), "x", "human"))).toBe("not_found");
  expect(code(() => replyThread(ctx, "cth_unknown000", "x", "human"))).toBe("not_found");
  expect(code(() => addThread(ctx, id, { ...anchor(), view: "" }, "x", "human"))).toBe("invalid_input");
});

test("a human reply resets delivery to draft; an agent reply leaves it", () => {
  const { ctx, id } = setup();
  const t = addThread(ctx, id, anchor(), "x", "human");
  setDelivery(ctx, [t.id], "delivered");
  expect(replyThread(ctx, t.id, "agent says", "agent-1").delivery).toBe("delivered");
  expect(replyThread(ctx, t.id, "human says", "human").delivery).toBe("draft");
  setDelivery(ctx, [t.id], "queued");
  expect(replyThread(ctx, t.id, "again", "human").delivery).toBe("draft");
});

test("threads survive closeProject and reopen, and list filters work", () => {
  const { ctx, id } = setup();
  const a = addThread(ctx, id, anchor("a"), "a1", "human");
  const b = addThread(ctx, id, anchor("b"), "b1", "human");
  setThreadState(ctx, b.id, "resolved", "human", {});
  setDelivery(ctx, [a.id], "queued");
  closeProject(ctx, id);
  expect(openProject(ctx, { root: "/proj/a", repo: null, relPath: null, name: "A" }).id).toBe(id);
  expect(listThreads(ctx, id).map(t => t.id)).toEqual([a.id, b.id]);
  expect(listThreads(ctx, id, { board: "b" }).map(t => t.id)).toEqual([b.id]);
  expect(listThreads(ctx, id, { state: "resolved" }).map(t => t.id)).toEqual([b.id]);
  expect(listThreads(ctx, id, { delivery: "queued" }).map(t => t.id)).toEqual([a.id]);
  expect(listThreads(ctx, "cnv_other00000")).toEqual([]);
});

test("exportThreads has every thread with comments in order", () => {
  const { ctx, id } = setup();
  const a = addThread(ctx, id, anchor("a"), "a1", "human");
  replyThread(ctx, a.id, "a2", "agent-1");
  addThread(ctx, id, anchor("b"), "b1", "human");
  const doc = JSON.parse(JSON.stringify(exportThreads(ctx, id))) as ReturnType<typeof exportThreads>;
  expect(doc.threads.map(t => t.comments.map(c => c.text))).toEqual([["a1", "a2"], ["b1"]]);
});

test("project revision is untouched by comment writes and the phase 2 tables exist", () => {
  const { ctx, id } = setup();
  bumpProject(ctx, id, undefined);
  const t = addThread(ctx, id, anchor(), "x", "human");
  replyThread(ctx, t.id, "y", "human");
  setThreadState(ctx, t.id, "resolved", "human", {});
  expect(getProject(ctx, id)!.rev).toBe(1);
  const tables = canvasDatabase(ctx).query<{ name: string }, []>("SELECT name FROM sqlite_master WHERE type = 'table'").all().map(r => r.name);
  for (const n of ["canvas_threads", "canvas_comments", "canvas_batches", "canvas_attachments"]) expect(tables).toContain(n);
});

test("only the human resolves or reopens; agents may only mark addressed", () => {
  const { ctx, id } = setup();
  const t = addThread(ctx, id, anchor(), "x", "human");
  expect(code(() => setThreadState(ctx, t.id, "resolved", "agent-1", {}))).toBe("not_allowed");
  expect(code(() => setThreadState(ctx, t.id, "open", "agent-1", {}))).toBe("not_allowed");
  setThreadState(ctx, t.id, "addressed", "agent-1", { revision: "r1" });
  expect(code(() => setThreadState(ctx, t.id, "open", "agent-1", {}))).toBe("not_allowed");
  expect(setThreadState(ctx, t.id, "open", "human", {}).state).toBe("open");
  expect(setThreadState(ctx, t.id, "resolved", "human", {}).state).toBe("resolved");
});

test("addressed sets delivery to addressed", () => {
  const { ctx, id } = setup();
  const t = addThread(ctx, id, anchor(), "x", "human");
  setDelivery(ctx, [t.id], "read");
  expect(setThreadState(ctx, t.id, "addressed", "agent-1", { revision: "r1" }).delivery).toBe("addressed");
});

test("setDelivery bumps rev and updatedAt of each affected thread", () => {
  const { ctx, id } = setup();
  const a = addThread(ctx, id, anchor(), "x", "human");
  const b = addThread(ctx, id, anchor(), "y", "human");
  ctx.now += 5;
  setDelivery(ctx, [a.id], "queued");
  const [ta, tb] = listThreads(ctx, id);
  expect([ta!.rev, ta!.updatedAt, tb!.rev, tb!.updatedAt]).toEqual([1, ctx.now, 0, b.updatedAt]);
});

test("addThread validates the anchor with anchorSchema", () => {
  const { ctx, id } = setup();
  expect(code(() => addThread(ctx, id, { ...anchor(), selector: "x".repeat(513) }, "x", "human"))).toBe("invalid_input");
  expect(code(() => addThread(ctx, id, { ...anchor(), text: "x".repeat(201) }, "x", "human"))).toBe("invalid_input");
  expect(code(() => addThread(ctx, id, { ...anchor(), boardX: Number.NaN }, "x", "human"))).toBe("invalid_input");
});
