/** The canvas store: project state from canvas.project.get, live entity events and conflicts on writes. */
import { expect, test } from "bun:test";
import { canvasStore } from "../app/src/data/canvas";
import { ApiError } from "../app/src/data/api";
import type { ApiEvent } from "../src/api/protocol";
import { attachment, boardState, fakeClient, OTHER_ID, PROJECT_ID, projectState, thread } from "./app-canvas-fixtures";

const event = (type: ApiEvent["type"], data: unknown, seq = 10): ApiEvent => ({ seq, at: 1, type, data });

async function opened(handlers: Parameters<typeof fakeClient>[0] = {}) {
  const fake = fakeClient({ "canvas.project.get": () => projectState(), ...handlers });
  const store = canvasStore(fake.client);
  await store.open(PROJECT_ID);
  return { ...fake, store };
}

test("open loads the project state with its preview base", async () => {
  const { store, calls } = await opened();
  expect(calls).toEqual([{ op: "canvas.project.get", params: { id: PROJECT_ID } }]);
  expect(store.state.value?.preview_base).toBe("/canvas-preview/tok/");
  expect(store.state.value?.boards.map(b => b.id)).toEqual(["sign-in-a", "pricing"]);
});

test("a canvas_board event replaces only that board", async () => {
  const { store } = await opened();
  const before = store.state.value!;
  const pricing = before.boards[1];
  store.applyEvent(event("canvas_board", { projectId: PROJECT_ID, ...boardState("sign-in-a", { title: "Sign in · A", status: "approved", hash: "b".repeat(64) }) }));
  const after = store.state.value!;
  expect(after.boards.map(b => b.id)).toEqual(["sign-in-a", "pricing"]);
  expect(after.boards[0]!.status).toBe("approved");
  expect(after.boards[0]!.hash).toBe("b".repeat(64));
  // The other board is the same object: nothing else re-renders.
  expect(after.boards[1]).toBe(pricing);
  expect(after.project).toBe(before.project);
  expect(after.preview_base).toBe(before.preview_base);
});

test("a canvas_board event adds a new incoming board and removes a deleted one", async () => {
  const { store } = await opened();
  store.applyEvent(event("canvas_board", { projectId: PROJECT_ID, ...boardState("sign-in-a", { view: "task:t1", incoming: true, author: "codex" }) }));
  expect(store.state.value!.boards.map(b => `${b.view}/${b.id}`)).toEqual(["base/sign-in-a", "base/pricing", "task:t1/sign-in-a"]);
  store.applyEvent(event("canvas_board", { id: `${PROJECT_ID}/base/pricing`, removed: true }, 11));
  expect(store.state.value!.boards.map(b => `${b.view}/${b.id}`)).toEqual(["base/sign-in-a", "task:t1/sign-in-a"]);
  // The {kind, id, value} envelope form is accepted too.
  store.applyEvent(event("canvas_board", { kind: "canvas_board", id: `${PROJECT_ID}/task:t1/sign-in-a`, removed: true }, 12));
  expect(store.state.value!.boards.map(b => `${b.view}/${b.id}`)).toEqual(["base/sign-in-a"]);
});

test("an event for another project is ignored", async () => {
  const { store } = await opened();
  const before = store.state.value;
  store.applyEvent(event("canvas_board", { projectId: OTHER_ID, ...boardState("sign-in-a", { status: "approved" }) }));
  store.applyEvent(event("canvas_board", { id: `${OTHER_ID}/base/pricing`, removed: true }));
  store.applyEvent(event("canvas_project", { id: OTHER_ID, name: "Other", root: "/tmp/o", rev: 9, index_error: "bad", boards: 0, views: [] }));
  expect(store.state.value).toBe(before);
});

test("a canvas_project event updates the open project and the project list", async () => {
  const { store } = await opened({ "canvas.project.list": () => ({ projects: [{ id: PROJECT_ID, name: "Sign-up flow", root: "/tmp/a", rev: 3, boards: 2, index_error: null }] }) });
  await store.list();
  store.applyEvent(event("canvas_project", { id: PROJECT_ID, name: "Sign-up", root: "/tmp/a", rev: 4, index_error: "Unexpected token", boards: 2, views: projectState().views }));
  expect(store.state.value!.project.rev).toBe(4);
  expect(store.state.value!.project.indexError).toBe("Unexpected token");
  expect(store.state.value!.project.name).toBe("Sign-up");
  expect(store.projects.value[0]!.rev).toBe(4);
  store.applyEvent(event("canvas_project", { id: PROJECT_ID, removed: true }, 11));
  expect(store.projects.value).toEqual([]);
  expect(store.state.value).toBeNull();
});

test("setBoard sends expect_rev and adopts the settled state", async () => {
  const { store, calls } = await opened({ "canvas.board.set": p => {
    const { preview_base: _drop, ...state } = projectState({ rev: 4, boards: [boardState("sign-in-a", { status: "approved" })] });
    expect(p).toEqual({ id: PROJECT_ID, board: "sign-in-a", expect_rev: 3, status: "approved" });
    return state;
  } });
  await store.setBoard("sign-in-a", { status: "approved" });
  expect(calls.map(c => c.op)).toEqual(["canvas.project.get", "canvas.board.set"]);
  expect(store.state.value!.project.rev).toBe(4);
  expect(store.state.value!.preview_base).toBe("/canvas-preview/tok/");
  expect(store.message.value).toBeNull();
});

test("a conflict from setBoard refetches and surfaces a message", async () => {
  let gets = 0;
  const { store, calls } = await opened({
    "canvas.project.get": () => projectState({ rev: ++gets === 1 ? 3 : 7 }),
    "canvas.board.set": () => { throw new ApiError("conflict", "canvas project is at revision 7, not 3"); },
  });
  await store.setBoard("sign-in-a", { status: "ready" });
  expect(calls.map(c => c.op)).toEqual(["canvas.project.get", "canvas.board.set", "canvas.project.get"]);
  expect(store.state.value!.project.rev).toBe(7);
  expect(store.message.value).toContain("changed");
});

test("blocking findings refuse ready with the service's reason, not the stale-revision text, and without a refetch", async () => {
  const reason = 'board sign-in-a cannot be ready: blocking findings from plugin fx-check-a (its words, not from pacer or the user): "Contrast is low"';
  const { store, calls } = await opened({ "canvas.board.set": () => { throw new ApiError("conflict", reason, undefined, 409, { reason: "findings_block" }); } });
  await store.setBoard("sign-in-a", { status: "ready" });
  expect(calls.map(c => c.op)).toEqual(["canvas.project.get", "canvas.board.set"]);
  expect(store.message.value).toBe(reason);
  expect(store.message.value).not.toContain("changed while you were working");
});

test("other write failures surface their message without a refetch", async () => {
  const { store, calls } = await opened({ "canvas.board.set": () => { throw new ApiError("not_allowed", "agent callers cannot approve"); } });
  await store.setBoard("sign-in-a", { status: "approved" });
  expect(calls.map(c => c.op)).toEqual(["canvas.project.get", "canvas.board.set"]);
  expect(store.message.value).toContain("agent callers cannot approve");
});

test("subscribers hear every change of a signal", async () => {
  const { store } = await opened();
  const seen: number[] = [];
  const off = store.state.subscribe(v => seen.push(v?.boards.length ?? -1));
  store.applyEvent(event("canvas_board", { id: `${PROJECT_ID}/base/pricing`, removed: true }));
  off();
  store.applyEvent(event("canvas_board", { id: `${PROJECT_ID}/base/sign-in-a`, removed: true }));
  expect(seen).toEqual([1]);
});

test("canvas_project events keep the project list live with no project open", async () => {
  const { client } = fakeClient({ "canvas.project.list": () => ({ projects: [{ id: PROJECT_ID, name: "Sign-up flow", root: "/tmp/a", rev: 3, boards: 2, index_error: null }] }) });
  const store = canvasStore(client);
  await store.list();
  store.applyEvent(event("canvas_project", { id: OTHER_ID, name: "Pricing", root: "/tmp/p", rev: 1, index_error: null, boards: 1, views: [] }));
  expect(store.projects.value.map(p => [p.id, p.name])).toEqual([[PROJECT_ID, "Sign-up flow"], [OTHER_ID, "Pricing"]]);
  store.applyEvent(event("canvas_project", { kind: "canvas_project", id: PROJECT_ID, removed: true }, 11));
  expect(store.projects.value.map(p => p.id)).toEqual([OTHER_ID]);
  expect(store.state.value).toBeNull();
});

test("a failed project list is reported in listError, not thrown", async () => {
  const { client } = fakeClient({ "canvas.project.list": () => { throw new ApiError("unavailable", "service is restarting"); } });
  const store = canvasStore(client);
  await store.list();
  expect(store.listError.value).toContain("service is restarting");
  expect(store.projects.value).toEqual([]);
});

test("a canvas_project event carries the index's sections and the base branch into the open project", async () => {
  const { store } = await opened();
  store.applyEvent(event("canvas_project", { id: PROJECT_ID, name: "Sign-up flow", root: "/tmp/a", rev: 4, index_error: null, boards: 2, views: projectState().views,
    sections: [{ id: "sign-in", title: "Sign in" }], branch: "design/signup" }));
  expect(store.state.value!.sections).toEqual([{ id: "sign-in", title: "Sign in" }]);
  expect(store.state.value!.branch).toBe("design/signup");
});

test("a canvas_project event older than the held revision is ignored; a gap refetches the project (R21)", async () => {
  const { store, calls } = await opened({ "canvas.project.list": () => ({ projects: [{ id: PROJECT_ID, name: "Sign-up flow", root: "/tmp/a", rev: 3, boards: 2, index_error: null }] }) });
  await store.list();
  const project = (rev: number, name: string) => event("canvas_project", { id: PROJECT_ID, name, root: "/tmp/a", rev, index_error: null, boards: 2, views: projectState().views });
  store.applyEvent(project(4, "Newer"));
  store.applyEvent(project(3, "Older"));
  expect(store.state.value!.project).toMatchObject({ rev: 4, name: "Newer" });
  expect(store.projects.value[0]).toMatchObject({ rev: 4, name: "Newer" });
  const gets = () => calls.filter(c => c.op === "canvas.project.get").length;
  const before = gets();
  store.applyEvent(project(9, "Jumped"));
  expect(gets()).toBe(before + 1);
});

// Comments (phase 2). Events carry only what agents may see, so the person's view comes from canvas.comment.list.
const listed = (...threads: unknown[]) => ({ "canvas.comment.list": () => ({ threads, more: false }) });
const settle = () => new Promise(r => setTimeout(r, 5));

test("threads are read a page at a time, oldest first", async () => {
  const { store, calls } = await opened({ "canvas.comment.list": p => p.after ? { threads: [thread("cth_b", "Two")], more: false } : { threads: [thread("cth_a", "One")], more: true } });
  await store.refreshThreads();
  expect(store.threads.value.map(t => t.id)).toEqual(["cth_a", "cth_b"]);
  expect(calls.filter(c => c.op === "canvas.comment.list").map(c => c.params.after)).toEqual([undefined, "cth_a"]);
});

test("a whole thread in an event is shown at once; an older one is ignored", async () => {
  const { store, calls } = await opened(listed(thread("cth_a", "One", { rev: 2 })));
  await store.refreshThreads();
  const reads = () => calls.filter(c => c.op === "canvas.comment.list").length, before = reads();
  store.applyEvent(event("canvas_comment", { ...thread("cth_a", "One", { rev: 3, delivery: "read" }) }));
  store.applyEvent(event("canvas_comment", { ...thread("cth_a", "One", { rev: 1, delivery: "queued" }) }));
  store.applyEvent(event("canvas_comment", { ...thread("cth_x", "Other project", { projectId: OTHER_ID }) }));
  expect(store.threads.value[0]!.delivery).toBe("read");
  expect(reads()).toBe(before);
});

test("an event without comments, or with unsent ones, refetches the thread and never empties it", async () => {
  let rev = 1;
  const { store, calls } = await opened({ "canvas.comment.list": () => ({ threads: [thread("cth_a", `Draft ${rev}`, { rev })], more: false }) });
  await store.refreshThreads();
  rev = 2;
  store.applyEvent(event("canvas_comment", { id: "cth_a", projectId: PROJECT_ID, state: "open", delivery: "draft", rev: 2 }));
  expect(store.threads.value[0]!.comments).toHaveLength(1);
  await settle();
  expect(store.threads.value[0]!.comments[0]!.text).toBe("Draft 2");
  rev = 3;
  store.applyEvent(event("canvas_comment", { ...thread("cth_a", "Sent part", { rev: 3 }), unsent: 1 }));
  await settle();
  expect(store.threads.value[0]!.comments[0]!.text).toBe("Draft 3");
  // A thread it did not know is read too; a burst of events costs at most one read more than the one under way.
  const before = calls.filter(c => c.op === "canvas.comment.list").length;
  for (let i = 0; i < 20; i++) store.applyEvent(event("canvas_comment", { id: `cth_n${i}`, projectId: PROJECT_ID, rev: 0 }));
  await settle();
  expect(calls.filter(c => c.op === "canvas.comment.list").length - before).toBeLessThanOrEqual(2);
});

test("a list read that started before a newer change does not undo it", async () => {
  let answer!: (v: unknown) => void;
  const { store } = await opened({ "canvas.comment.list": () => new Promise(r => { answer = r; }), "canvas.comment.add": () => ({ thread: thread("cth_new", "New") }) });
  const reading = store.refreshThreads();
  await settle();
  expect((await store.addComment(thread("x", "x").anchor, "New")).ok).toBe(true);
  answer({ threads: [thread("cth_a", "One")], more: false });
  await reading;
  expect(store.threads.value.map(t => t.id)).toEqual(["cth_a", "cth_new"]);
});

test("a comment whose answer was lost is stored once: saved again, it has the same request id, until it or its place changes", async () => {
  let ok = false;
  const answer = () => { if (!ok) throw new TypeError("Failed to fetch"); return { thread: thread("cth_a", "One") }; };
  const { store, calls } = await opened({ ...listed(), "canvas.comment.add": answer, "canvas.comment.reply": answer });
  const anchor = thread("x", "x").anchor, t = thread("cth_a", "One");
  expect(await store.addComment(anchor, "New")).toEqual({ ok: false, message: "The service could not be reached. Try again." });
  await store.addComment(anchor, "Other");
  await store.addComment({ ...anchor, boardX: 7 }, "New");
  ok = true;
  await store.addComment(anchor, "New");
  await store.addComment(anchor, "New");
  ok = false;
  await store.replyTo(t, "New");
  await store.replyTo({ ...t, rev: 1 }, "New");
  const ids = calls.filter(c => /add|reply/.test(c.op)).map(c => c.params.request_id);
  expect(ids.every(x => typeof x === "string" && x.length > 0 && x.length <= 128)).toBe(true);
  expect(ids.map(x => ids.indexOf(x))).toEqual([0, 1, 2, 0, 4, 5, 5]);
});

test("a comment on a board that was removed says so in words", async () => {
  const { store } = await opened({ ...listed(), "canvas.comment.add": () => { throw Object.assign(new Error("unknown board a in view base"), { code: "not_found" }); } });
  expect((await store.addComment(thread("x", "x").anchor, "New")).message).toBe("This board is no longer on the canvas. Your text is kept for another board.");
});

test("reading the project again is no news of an agent that has not been heard of since", async () => {
  let lastSeenAt = 1;
  const { store } = await opened({ "canvas.project.get": () => ({ ...projectState(), attachments: [attachment({ waiting: true, lastSeenAt })] }) });
  store.attachments.value = store.attachments.value.map(a => ({ ...a, seenMs: 5 }));
  await store.open(PROJECT_ID);
  expect(store.attachments.value[0]!.seenMs).toBe(5);
  lastSeenAt = 2;
  await store.open(PROJECT_ID);
  expect(store.attachments.value[0]!.seenMs).toBeGreaterThan(5);
});

test("a reply or state change names the revision it saw; a conflict shows the latest and says so", async () => {
  const { store, calls } = await opened({ ...listed(thread("cth_a", "One", { rev: 5 })), "canvas.comment.reply": () => { throw Object.assign(new Error("stale"), { code: "conflict" }); } });
  const result = await store.replyTo(thread("cth_a", "One", { rev: 4 }), "More");
  expect(result.ok).toBe(false);
  expect(result.message).toContain("your text is kept");
  expect(calls.find(c => c.op === "canvas.comment.reply")!.params).toEqual({ thread: "cth_a", text: "More", expect_rev: 4, request_id: expect.any(String) });
  expect(store.threads.value[0]!.rev).toBe(5);
});

test("attachments come with the project and follow canvas_attachment events", async () => {
  const { store } = await opened({ "canvas.project.get": () => ({ ...projectState(), attachments: [attachment()] }) });
  expect(store.attachments.value.map(a => a.participant)).toEqual(["external:codex:s1"]);
  store.applyEvent(event("canvas_attachment", { ...attachment({ waiting: true }), id: `${PROJECT_ID}/base` }));
  expect(store.attachments.value).toHaveLength(1);
  expect(store.attachments.value[0]!.waiting).toBe(true);
  store.applyEvent(event("canvas_attachment", { id: `${OTHER_ID}/base`, removed: true }));
  expect(store.attachments.value).toHaveLength(1);
  store.applyEvent(event("canvas_attachment", { id: `${PROJECT_ID}/base`, removed: true }));
  expect(store.attachments.value).toEqual([]);
});

test("the send mode follows its write and other windows' events", async () => {
  const { store } = await opened({ "canvas.project.set": p => { const s = projectState(); return { ...s, project: { ...s.project, sendMode: p.send_mode } }; } });
  await store.setSendMode("immediate");
  expect(store.state.value!.project.sendMode).toBe("immediate");
  expect(store.state.value!.preview_base).toBe("/canvas-preview/tok/");
  store.applyEvent(event("canvas_project", { id: PROJECT_ID, name: "Sign-up flow", root: "/tmp/a", rev: 3, index_error: null, boards: 2, send_mode: "batch" }));
  expect(store.state.value!.project.sendMode).toBe("batch");
});

test("sending remembers why a view's comments are still queued, and forgets it once they are delivered", async () => {
  let error: string | undefined = "The attached agent is not waiting for comments.";
  const { store } = await opened({ "canvas.comment.send": () => ({ batches: [{ id: "cbt_a", view: "base", threadIds: ["cth_a"], path: error ? "queued" : "lane", target: null, at: 1, ...(error ? { error } : {}) }], threads: [thread("cth_a", "One", { rev: 1, delivery: error ? "queued" : "delivered" })] }) });
  expect((await store.sendComments()).ok).toBe(true);
  expect(store.queuedReason.value).toEqual({ base: error });
  error = undefined;
  await store.sendComments();
  expect(store.queuedReason.value).toEqual({});
  expect(store.threads.value[0]!.rev).toBe(1);
});

test("the design system is read through the project's own check kind, and a missing kind says its title", async () => {
  const kind = (k: string, plugin: string, enabled: boolean) => ({ kind: k, title: `${k} title`, plugin, state: "enabled", enabled, tools: [], commands: [] });
  const called: string[] = [];
  const { store } = await opened({
    "canvas.project.get": () => ({ ...projectState(), check_kinds: ["second"] }),
    "canvas.kind.list": () => ({ kinds: [kind("first", "plugin-first", true), kind("second", "plugin-second", true)] }),
    "plugin.tool.call": (p: Record<string, unknown>) => { called.push(String(p.plugin)); return { content: [{ type: "text", text: JSON.stringify({ system: null }) }] }; },
  });
  await store.readKinds();
  await store.readSystem().catch(() => null);
  expect(called).toEqual(["plugin-second"]);
  // The project's kind is off: no other kind answers for it, and the words are the kind's, not a fixed name.
  await store.readKinds();
  const off = await opened({
    "canvas.project.get": () => ({ ...projectState(), check_kinds: ["second"] }),
    "canvas.kind.list": () => ({ kinds: [kind("first", "plugin-first", true), kind("second", "plugin-second", false)] }),
  });
  await off.store.readKinds();
  await expect(off.store.readSystem()).rejects.toThrow("second title is not turned on");
});

test("kinds, the project's check kinds and findings are read again after enable and disable, and on plugin and canvas_project events", async () => {
  let enabled = false, named: string[] = [], listed = 0;
  const kind = () => ({ kind: "design", title: "Design", plugin: "pacer-design", state: "enabled", enabled, tools: [], commands: [] });
  const { store } = await opened({
    "canvas.project.get": () => ({ ...projectState(), check_kinds: named }),
    "canvas.kind.list": () => { listed++; return { kinds: [kind()] }; },
    "canvas.kind.enable": () => { enabled = true; named = ["design"]; return {}; },
    "canvas.kind.disable": () => { enabled = false; return {}; },
    "canvas.finding.list": () => ({ findings: [] }),
  });
  await store.readKinds();
  expect(store.state.value?.check_kinds).toEqual([]);
  await store.enableKind("design");
  expect(store.kinds.value?.[0]?.enabled).toBe(true);
  expect(store.state.value?.check_kinds).toEqual(["design"]);
  await store.disableKind("design");
  expect(store.kinds.value?.[0]?.enabled).toBe(false);
  // Another window turns it on: the plugin event brings the tabs, with no reload.
  enabled = true;
  store.applyEvent(event("plugin", { id: "pacer-design", state: "enabled" }));
  await settle();
  expect(store.kinds.value?.[0]?.enabled).toBe(true);
  // An agent adds the kind to canvas.json: the project event refreshes check_kinds.
  named = ["design", "other"];
  const before = listed;
  store.applyEvent(event("canvas_project", { id: PROJECT_ID, name: "P", root: "/p", rev: store.state.value!.project.rev }, 11));
  await settle();
  expect(listed).toBeGreaterThan(before);
  expect(store.state.value?.check_kinds).toEqual(["design", "other"]);
});
