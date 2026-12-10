import { expect, test } from "bun:test";
import { existsSync, mkdirSync, readdirSync, readFileSync, realpathSync, renameSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { Database } from "bun:sqlite";
import { join, relative } from "node:path";
import { callOp } from "../src/api/ops";
import { eventsSince } from "../src/api/events";
import { helloBody } from "../src/api/protocol";
import { V3_ONLY_OPS, v2Hello } from "../src/api/v2-compat";
import { assertCallerCanInvoke } from "../src/api/caller-policy";
import { addThread, replyThread } from "../src/canvas/comments";
import { replaceFindings, withIds } from "../src/canvas/findings";
import { listRevisions, readBlob, recordRevision } from "../src/canvas/store";
import type { ProjectState, BoardState } from "../src/canvas/scan";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";

const CANVAS_OPS = [
  "canvas.project.list", "canvas.project.open", "canvas.project.create", "canvas.project.get", "canvas.project.close",
  "canvas.project.export", "canvas.board.list", "canvas.board.get", "canvas.board.set", "canvas.board.add", "canvas.board.remove",
  "canvas.board.revisions", "canvas.board.restore",
  "canvas.project.set", "canvas.attach", "canvas.detach", "canvas.comment.list", "canvas.comment.add", "canvas.comment.reply",
  "canvas.comment.setState", "canvas.comment.send", "canvas.comment.wait", "canvas.board.report", "canvas.board.screenshot",
  "canvas.finding.list", "canvas.check.run",
];
const HUMAN = { participant: "human" };
const entry = (id: string, extra: Record<string, unknown> = {}) => ({ id, file: `${id}.html`, title: id.toUpperCase(), x: 0, y: 0, w: 400, h: 300, status: "draft", ...extra });

type Got = ProjectState & { preview_base: string };

/** A project folder with two boards and a shared asset, opened through the operation. */
async function fixture(ctx: Ctx = fakeCtx()) {
  const root = join(realpathSync(tmpDir()), "design", "app");
  mkdirSync(join(root, "system"), { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [entry("a"), entry("b")] }));
  writeFileSync(join(root, "a.html"), "<p>a one</p>");
  writeFileSync(join(root, "b.html"), "<p>b</p>");
  writeFileSync(join(root, "system", "tokens.css"), ":root{--x:1}");
  const state = await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState;
  return { ctx, root, state, id: state.project.id };
}

const boardEvents = (ctx: Ctx, after = 0) => eventsSince(ctx, after, 3).events.filter(e => e.type === "canvas_board");
const lastSeq = (ctx: Ctx) => eventsSince(ctx, 0, 3).events.at(-1)?.seq ?? 0;

async function rejects(p: Promise<unknown>, code: string) {
  let err: unknown;
  try { await p; } catch (e) { err = e; }
  expect(err).toBeDefined();
  expect((err as { code?: string }).code).toBe(code);
}

test("create then get returns the project with zero boards and its preview base", async () => {
  const ctx = fakeCtx();
  const path = join(realpathSync(tmpDir()), "design", "new");
  const created = await callOp(ctx, "canvas.project.create", { path, name: "New" }, HUMAN) as ProjectState;
  expect(JSON.parse(readFileSync(join(path, "canvas.json"), "utf8"))).toEqual({ v: 1, name: "New", boards: [] });
  expect(created.project).toMatchObject({ root: path, name: "New", repo: null, relPath: null });
  const got = await callOp(ctx, "canvas.project.get", { id: created.project.id }) as Got;
  expect(got.boards).toEqual([]);
  expect(got.project.id).toBe(created.project.id);
  expect(got.preview_base).toBe(`/canvas-preview/${got.project.token}/`);
  expect(got.project.token).toMatch(/^[0-9a-f]{64}$/);
  // A second create on the same folder is refused.
  await rejects(callOp(ctx, "canvas.project.create", { path, name: "Again" }, HUMAN), "conflict");
  const listed = await callOp(ctx, "canvas.project.list", {}) as { projects: unknown[] };
  expect(listed.projects).toEqual([{ id: created.project.id, name: "New", root: path, rev: got.project.rev, boards: 0, index_error: null, ready: 0, approved: 0 }]);
});

test("open derives the repository and relative path from the git toplevel and names the project from canvas.json", async () => {
  const ctx = fakeCtx();
  const repo = realpathSync(tmpDir());
  const r = Bun.spawnSync(["git", "init", "-q", "-b", "main"], { cwd: repo });
  expect(r.exitCode).toBe(0);
  const root = join(repo, "design", "app");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "From index", boards: [] }));
  const state = await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState;
  expect(state.project).toMatchObject({ root, repo, relPath: "design/app", name: "From index" });
  // A folder without canvas.json is not a project: not_found, naming the command that makes one (R24).
  const bare = join(realpathSync(tmpDir()), "bare");
  mkdirSync(bare);
  let err: { code?: string; message?: string } | undefined;
  try { await callOp(ctx, "canvas.project.open", { path: bare }, HUMAN); } catch (e) { err = e as typeof err; }
  expect(err?.code).toBe("not_found");
  expect(err?.message).toContain("pacer canvas create");
  expect((await callOp(ctx, "canvas.project.list", {}) as { projects: { root: string }[] }).projects.map(p => p.root)).toEqual([root]);
});

test("board.set with a stale expect_rev throws conflict and leaves the index alone", async () => {
  const { ctx, root, state, id } = await fixture();
  const before = readFileSync(join(root, "canvas.json"), "utf8");
  await rejects(callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: state.project.rev + 5, title: "Nope" }), "conflict");
  expect(readFileSync(join(root, "canvas.json"), "utf8")).toBe(before);
  const next = await callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: state.project.rev, title: "Yes", x: 10, section: "s", viewport: "phone" }) as ProjectState;
  expect(next.project.rev).toBe(state.project.rev + 1);
  expect(next.boards.find(b => b.id === "a")).toMatchObject({ title: "Yes", x: 10, section: "s", viewport: "phone" });
  // The old revision is stale now.
  await rejects(callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: state.project.rev, title: "Late" }), "conflict");
  await rejects(callOp(ctx, "canvas.board.set", { id, board: "zzz", expect_rev: next.project.rev, title: "x" }), "not_found");
  await rejects(callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: next.project.rev, variant_of: "missing" }), "invalid_input");
  const variant = await callOp(ctx, "canvas.board.set", { id, board: "b", expect_rev: next.project.rev, variant_of: "a" }) as ProjectState;
  expect(variant.boards.find(b => b.id === "b")!.variantOf).toBe("a");
});

test("status approved needs the human participant: executor and planner sessions are refused", async () => {
  const { ctx, root, state, id } = await fixture();
  const set = (c: Ctx, deps = {}) => callOp(c, "canvas.board.set", { id, board: "a", expect_rev: state.project.rev, status: "approved" }, deps);

  // An executor whose worktree holds the project is otherwise allowed to act on it.
  const task = createTask(ctx, { brief: { goal: "design", repo: root }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = join(root, ".."); });
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task.id } };
  await rejects(set(executor), "not_allowed");
  expect(() => assertCallerCanInvoke(executor, "canvas.board.set", { id, board: "a", expect_rev: 1, status: "approved" })).toThrow(/approved/);
  const ok = await callOp(executor, "canvas.board.set", { id, board: "a", expect_rev: state.project.rev, status: "ready" }) as ProjectState;
  expect(ok.boards.find(b => b.id === "a")!.status).toBe("ready");

  const planner: Ctx = { ...ctx, env: { ...ctx.env, CLAUDECODE: "1" } };
  await rejects(callOp(planner, "canvas.board.set", { id, board: "a", expect_rev: ok.project.rev, status: "approved" }, HUMAN), "not_allowed");
  await rejects(callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: ok.project.rev, status: "approved" }), "not_allowed");

  const approved = await callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: ok.project.rev, status: "approved" }, HUMAN) as ProjectState;
  expect(approved.boards.find(b => b.id === "a")!.status).toBe("approved");
  const app = await callOp(ctx, "canvas.board.set", { id, board: "b", expect_rev: approved.project.rev, status: "approved" }, { appAuthenticated: true }) as ProjectState;
  expect(app.boards.find(b => b.id === "b")!.status).toBe("approved");
});

test("board.add indexes a board file without hand-editing canvas.json: sized, placed, validated", async () => {
  const { ctx, root, state, id } = await fixture();
  writeFileSync(join(root, "c.html"), "<p>c</p>");
  mkdirSync(join(root, "screens"));
  writeFileSync(join(root, "screens", "d.html"), "<p>d</p>");
  const add = (params: Record<string, unknown>, rev: number, deps = {}) => callOp(ctx, "canvas.board.add", { id, expect_rev: rev, ...params }, deps) as Promise<ProjectState>;

  // A new row below the boards, desktop-sized, a draft.
  const one = await add({ board: "c", file: "c.html", title: "Sign-up card" }, state.project.rev);
  expect(one.boards.find(b => b.id === "c")).toMatchObject({ file: "c.html", title: "Sign-up card", x: 0, y: 420, w: 1440, h: 900, status: "draft" });
  // A variant goes to the right of its base's row, sized for its viewport.
  const two = await add({ board: "d", file: "screens/d.html", title: "Phone", viewport: "phone", variant_of: "c" }, one.project.rev);
  expect(two.boards.find(b => b.id === "d")).toMatchObject({ x: 1520, y: 420, w: 375, h: 812, viewport: "phone", variantOf: "c", status: "draft" });
  const written = JSON.parse(readFileSync(join(root, "canvas.json"), "utf8"));
  expect(written.boards.map((b: { id: string }) => b.id)).toEqual(["a", "b", "c", "d"]);
  expect(written.boards[3]).toEqual({ id: "d", file: "screens/d.html", title: "Phone", x: 1520, y: 420, w: 375, h: 812, viewport: "phone", status: "draft", variantOf: "c" });

  const rev = two.project.rev;
  await rejects(add({ board: "c", file: "c.html", title: "Again" }, rev), "conflict"); // id in use
  await rejects(add({ board: "e", file: "c.html", title: "E" }, rev - 1), "conflict"); // stale revision
  await rejects(add({ board: "e", file: "missing.html", title: "E" }, rev), "invalid_input");
  await rejects(add({ board: "e", file: "../outside.html", title: "E" }, rev), "invalid_input");
  await rejects(add({ board: "e", file: "c.css", title: "E" }, rev), "invalid_input");
  await rejects(add({ board: "e", file: "c.html", title: "E", variant_of: "nope" }, rev), "invalid_input");
  // Only draft or ready: the status the person gives (approved) and anything invalid never reach canvas.json.
  for (const status of ["approved", "in-review"]) await rejects(add({ board: "e", file: "c.html", title: "E", status }, rev), "invalid_input");
  await rejects(add({ board: "e", file: "c.html", title: "" }, rev), "invalid_input");
  expect(JSON.parse(readFileSync(join(root, "canvas.json"), "utf8")).boards).toHaveLength(4);

  // ready: added, then set ready as board.set does (no check plugin applies here).
  writeFileSync(join(root, "e.html"), "<p>e</p>");
  const ready = await add({ board: "e", file: "e.html", title: "E", status: "ready", x: 10, y: 20, w: 300, h: 200, section: "states" }, rev);
  expect(ready.boards.find(b => b.id === "e")).toMatchObject({ x: 10, y: 20, w: 300, h: 200, section: "states", status: "ready" });
  // An agent (a planner session) adds boards too.
  writeFileSync(join(root, "f.html"), "<p>f</p>");
  const planner: Ctx = { ...ctx, env: { ...ctx.env, CLAUDECODE: "1" } };
  const byAgent = await callOp(planner, "canvas.board.add", { id, board: "f", file: "f.html", title: "F", expect_rev: ready.project.rev }) as ProjectState;
  expect(byAgent.boards.find(b => b.id === "f")!.status).toBe("draft");
});

test("an executor session may open only paths inside its own worktree", async () => {
  const ctx = fakeCtx();
  const worktree = realpathSync(tmpDir());
  const inside = join(worktree, "design", "mine");
  mkdirSync(inside, { recursive: true });
  writeFileSync(join(inside, "canvas.json"), JSON.stringify({ v: 1, name: "Mine", boards: [] }));
  const outside = join(realpathSync(tmpDir()), "design", "other");
  mkdirSync(outside, { recursive: true });
  writeFileSync(join(outside, "canvas.json"), JSON.stringify({ v: 1, name: "Other", boards: [] }));
  const task = createTask(ctx, { brief: { goal: "design", repo: worktree }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = worktree; });
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task.id } };

  await rejects(callOp(executor, "canvas.project.open", { path: outside }), "not_allowed");
  expect(() => assertCallerCanInvoke(executor, "canvas.project.open", { path: outside })).toThrow(/worktree/);
  // A symlink inside the worktree that points outside does not widen the scope.
  symlinkSync(outside, join(worktree, "escape"));
  await rejects(callOp(executor, "canvas.project.open", { path: join(worktree, "escape") }), "not_allowed");
  await rejects(callOp(executor, "canvas.project.create", { path: join(realpathSync(tmpDir()), "x"), name: "X" }), "not_allowed");

  const mine = await callOp(executor, "canvas.project.open", { path: inside }) as ProjectState;
  expect(mine.project.name).toBe("Mine");
  // Projects outside the worktree are invisible and refused by id.
  const other = await callOp(ctx, "canvas.project.open", { path: outside }, HUMAN) as ProjectState;
  await rejects(callOp(executor, "canvas.project.get", { id: other.project.id }), "not_allowed");
  const listed = await callOp(executor, "canvas.project.list", {}) as { projects: { id: string }[] };
  expect(listed.projects.map(p => p.id)).toEqual([mine.project.id]);
  // Planner and human callers may open any local path.
  const planner: Ctx = { ...ctx, env: { ...ctx.env, CLAUDECODE: "1" } };
  expect((await callOp(planner, "canvas.project.open", { path: outside }) as ProjectState).project.id).toBe(other.project.id);
});

test("board.set publishes one canvas_board entity event visible through eventsSince", async () => {
  const { ctx, state, id } = await fixture();
  expect(boardEvents(ctx).length).toBeGreaterThan(0);
  const seq = lastSeq(ctx);
  await callOp(ctx, "canvas.board.set", { id, board: "a", expect_rev: state.project.rev, title: "Renamed" });
  const events = boardEvents(ctx, seq);
  expect(events).toHaveLength(1);
  expect(events[0]!.data).toMatchObject({ projectId: id, id: "a", view: "base", title: "Renamed" });
  expect(eventsSince(ctx, seq, 3).events.filter(e => e.type === "canvas_project")).toHaveLength(1);
});

test("board.get adds the preview url; list, revisions and remove", async () => {
  const { ctx, root, state, id } = await fixture();
  const got = await callOp(ctx, "canvas.board.get", { id, board: "a" }) as BoardState & { preview_url: string };
  expect(got.preview_url).toBe(`/canvas-preview/${state.project.token}/base/a.html`);
  await rejects(callOp(ctx, "canvas.board.get", { id, board: "a", view: "task:t-20261207-000000-abcd" }), "not_found");
  const listed = await callOp(ctx, "canvas.board.list", { id }) as { boards: BoardState[] };
  expect(listed.boards.map(b => b.id)).toEqual(["a", "b"]);
  const revs = await callOp(ctx, "canvas.board.revisions", { id, board: "a" }) as { revisions: { hash: string; author: string }[] };
  expect(revs.revisions).toHaveLength(1);
  expect(revs.revisions[0]!.author).toBe("file");

  await callOp(ctx, "canvas.board.set", { id, board: "b", expect_rev: state.project.rev, variant_of: "a" });
  const cur = (await callOp(ctx, "canvas.project.get", { id }) as Got).project.rev;
  const removed = await callOp(ctx, "canvas.board.remove", { id, board: "a", expect_rev: cur }) as ProjectState;
  expect(removed.boards.map(b => b.id)).toEqual(["b"]);
  expect(removed.boards[0]!.variantOf).toBeUndefined();
  expect(existsSync(join(root, "a.html"))).toBe(true);
  await rejects(callOp(ctx, "canvas.board.remove", { id, board: "a", expect_rev: cur }), "conflict");
});

test("board.restore writes the earlier bytes and records a revision with author restore", async () => {
  const { ctx, root, id } = await fixture();
  const first = listRevisions(ctx, id, "a.html", "base")[0]!;
  writeFileSync(join(root, "a.html"), "<p>a two</p>");
  const mid = await callOp(ctx, "canvas.project.get", { id }) as Got;
  expect(listRevisions(ctx, id, "a.html", "base")).toHaveLength(2);
  await rejects(callOp(ctx, "canvas.board.restore", { id, board: "a", hash: first.hash, expect_rev: mid.project.rev + 1 }), "conflict");
  expect(readFileSync(join(root, "a.html"), "utf8")).toBe("<p>a two</p>");
  await rejects(callOp(ctx, "canvas.board.restore", { id, board: "a", hash: "0".repeat(64), expect_rev: mid.project.rev }), "not_found");

  const restored = await callOp(ctx, "canvas.board.restore", { id, board: "a", hash: first.hash, expect_rev: mid.project.rev }) as ProjectState;
  expect(readFileSync(join(root, "a.html"), "utf8")).toBe("<p>a one</p>");
  const revs = listRevisions(ctx, id, "a.html", "base");
  expect(revs.map(r => r.author)).toEqual(["file", "file", "restore"]);
  expect(revs.at(-1)!.hash).toBe(first.hash);
  expect(restored.boards.find(b => b.id === "a")!.hash).toBe(first.hash);
  expect(restored.project.rev).toBe(mid.project.rev + 1);
  expect(readdirSync(root).filter(f => f.includes(".tmp"))).toEqual([]);
});

test("export writes canvas.json, the boards and the assets folder and nothing else", async () => {
  const { ctx, root, id } = await fixture();
  writeFileSync(join(root, "notes.txt"), "private");
  writeFileSync(join(root, "unlisted.html"), "<p>not on the canvas</p>");
  mkdirSync(join(root, "system", "fonts"));
  writeFileSync(join(root, "system", "fonts", "a.woff2"), "font");
  const secret = join(realpathSync(tmpDir()), "secret.txt");
  writeFileSync(secret, "outside");
  symlinkSync(secret, join(root, "system", "link.txt"));

  await rejects(callOp(ctx, "canvas.project.export", { id, out: join(root, "export") }), "invalid_input");
  const busy = realpathSync(tmpDir());
  writeFileSync(join(busy, "x"), "x");
  await rejects(callOp(ctx, "canvas.project.export", { id, out: busy }), "conflict");

  const thread = addThread(ctx, id, { board: "a", view: "base", file: "a.html", boardX: 1, boardY: 2 }, "first", "human");
  replyThread(ctx, thread.id, "second", "agent-1");
  // A comments.json already in the project folder is refused, before anything is written.
  writeFileSync(join(root, "comments.json"), "[]");
  const refused = join(realpathSync(tmpDir()), "refused");
  await rejects(callOp(ctx, "canvas.project.export", { id, out: refused }), "conflict");
  expect(existsSync(refused)).toBe(false);
  rmSync(join(root, "comments.json"));

  const out = join(realpathSync(tmpDir()), "export");
  const result = await callOp(ctx, "canvas.project.export", { id, out }, HUMAN) as { out: string; files: number };
  const walk = (dir: string): string[] => readdirSync(dir, { withFileTypes: true })
    .flatMap(d => d.isDirectory() ? walk(join(dir, d.name)) : [relative(out, join(dir, d.name))]);
  expect(walk(out).sort()).toEqual(["a.html", "b.html", "canvas.json", "comments.json", "system/fonts/a.woff2", "system/tokens.css"]);
  expect(result).toEqual({ out, files: 6 });
  const comments = JSON.parse(readFileSync(join(out, "comments.json"), "utf8")) as { threads: { comments: { text: string }[] }[] };
  expect(comments.threads.map(t => t.comments.map(c => c.text))).toEqual([["first", "second"]]);
  expect(statSync(join(out, "comments.json")).mode & 0o777).toBe(0o600);
  expect(readFileSync(join(out, "a.html"), "utf8")).toBe("<p>a one</p>");
});

test("close drops the project from the list and later operations on it", async () => {
  const { ctx, id } = await fixture();
  const seq = lastSeq(ctx);
  expect(await callOp(ctx, "canvas.project.close", { id })).toEqual({ closed: true });
  // Its boards are reported removed with it (A11).
  expect(boardEvents(ctx, seq).map(e => e.data)).toEqual([{ id: `${id}/base/a`, removed: true }, { id: `${id}/base/b`, removed: true }]);
  expect((await callOp(ctx, "canvas.project.list", {}) as { projects: unknown[] }).projects).toEqual([]);
  await rejects(callOp(ctx, "canvas.project.get", { id }), "not_found");
  expect(eventsSince(ctx, 0, 3).events.filter(e => e.type === "canvas_project").at(-1)!.data).toEqual({ id, removed: true });
});

test("hello lists every canvas operation and event kind, v3 only", () => {
  const hello = helloBody();
  for (const op of CANVAS_OPS) {
    expect(hello.ops).toContain(op);
    expect(V3_ONLY_OPS.has(op)).toBe(true);
    expect(v2Hello().ops).not.toContain(op);
  }
  expect(hello.events).toContain("canvas_project");
  expect(hello.events).toContain("canvas_board");
  expect(hello.events).toContain("canvas_finding");
  expect(v2Hello().events).not.toContain("canvas_board");
  expect(v2Hello().events).not.toContain("canvas_finding");
});

// ---- Fix round 1 ----

/** An executor whose worktree holds an opened project; plus a project outside it. */
async function executorSetup() {
  const ctx = fakeCtx();
  const worktree = realpathSync(tmpDir());
  const mineRoot = join(worktree, "design", "app");
  const outsideBase = realpathSync(tmpDir());
  const outsideRoot = join(outsideBase, "design", "app");
  for (const root of [mineRoot, outsideRoot]) {
    mkdirSync(join(root, "system"), { recursive: true });
    writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: root === mineRoot ? "Mine" : "Outside", boards: [entry("a")] }));
    writeFileSync(join(root, "a.html"), root === mineRoot ? "<p>mine</p>" : "<p>outside</p>");
  }
  const task = createTask(ctx, { brief: { goal: "design", repo: worktree }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = worktree; });
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task.id } };
  const mine = await callOp(executor, "canvas.project.open", { path: mineRoot }) as ProjectState;
  const outside = await callOp(ctx, "canvas.project.open", { path: outsideRoot }, HUMAN) as ProjectState;
  return { ctx, executor, worktree, mineRoot, outsideBase, outsideRoot, mine, outside };
}

test("executor scope covers every mutating op and the export target", async () => {
  const { ctx, executor, worktree, outside, mine } = await executorSetup();
  const id = outside.project.id, rev = outside.project.rev;
  const hash = listRevisions(ctx, id, "a.html", "base")[0]!.hash;
  await rejects(callOp(executor, "canvas.board.set", { id, board: "a", expect_rev: rev, title: "x" }), "not_allowed");
  await rejects(callOp(executor, "canvas.board.remove", { id, board: "a", expect_rev: rev }), "not_allowed");
  await rejects(callOp(executor, "canvas.board.add", { id, board: "c", file: "a.html", title: "C", expect_rev: rev }), "not_allowed");
  await rejects(callOp(executor, "canvas.board.restore", { id, board: "a", hash, expect_rev: rev }), "not_allowed");
  await rejects(callOp(executor, "canvas.project.export", { id, out: join(worktree, "out-1") }), "not_allowed");
  await rejects(callOp(executor, "canvas.project.close", { id }), "not_allowed");
  // Its own project, exported outside the worktree.
  await rejects(callOp(executor, "canvas.project.export", { id: mine.project.id, out: join(realpathSync(tmpDir()), "out") }), "not_allowed");
  expect(await callOp(executor, "canvas.project.export", { id: mine.project.id, out: join(worktree, "out-2") })).toEqual({ out: join(worktree, "out-2"), files: 3 });
  expect(readFileSync(join(outside.project.root, "canvas.json"), "utf8")).toContain("Outside");
});

test("an executor adds a board to its own project in its worktree, draft or ready", async () => {
  const { executor, mineRoot, mine } = await executorSetup();
  writeFileSync(join(mineRoot, "b.html"), "<p>b</p>");
  writeFileSync(join(mineRoot, "c.html"), "<p>c</p>");
  const added = await callOp(executor, "canvas.board.add", { id: mine.project.id, board: "b", file: "b.html", title: "B", expect_rev: mine.project.rev }) as ProjectState;
  expect(added.boards.find(b => b.id === "b")).toMatchObject({ status: "draft", file: "b.html" });
  const ready = await callOp(executor, "canvas.board.add", { id: mine.project.id, board: "c", file: "c.html", title: "C", status: "ready", expect_rev: added.project.rev }) as ProjectState;
  expect(ready.boards.find(b => b.id === "c")!.status).toBe("ready");
  expect(JSON.parse(readFileSync(join(mineRoot, "canvas.json"), "utf8")).boards.map((b: { id: string }) => b.id)).toEqual(["a", "b", "c"]);
});

test("an executor lists findings of its own project and view only", async () => {
  const { ctx, executor, outside, mine } = await executorSetup();
  const put = async (project: string, rule: string) => {
    const hash = ((await callOp(ctx, "canvas.project.get", { id: project }, HUMAN)) as ProjectState).boards[0]!.hash!;
    replaceFindings(ctx, project, "base", "a", withIds(project, "base", "a", hash, [{ plugin: "fx", rule, severity: "warn", message: rule }]));
  };
  await put(mine.project.id, "mine-base");
  await put(outside.project.id, "outside");
  const own = await callOp(executor, "canvas.finding.list", { id: mine.project.id }) as { findings: { rule: string }[] };
  expect(own.findings.map(f => f.rule)).toEqual(["mine-base"]);
  await rejects(callOp(executor, "canvas.finding.list", { id: outside.project.id }), "not_allowed");
  await rejects(callOp(executor, "canvas.finding.list", { id: mine.project.id, view: "task:t-20261207-000000-abcd" }), "not_found");
  await rejects(callOp(executor, "canvas.check.run", { id: outside.project.id }), "not_allowed");
  await rejects(callOp(executor, "canvas.check.run", { id: mine.project.id, view: "task:t-20261207-000000-abcd" }), "not_found");
  // The person's own read of the same project.
  const all = await callOp(ctx, "canvas.finding.list", { id: mine.project.id }, HUMAN) as { findings: { rule: string }[] };
  expect(all.findings.map(f => f.rule)).toEqual(["mine-base"]);
});

test("a worktree folder swapped for a link to an outside project is refused on the real path", async () => {
  const { ctx, executor, worktree, outsideBase, outsideRoot, mine } = await executorSetup();
  const id = mine.project.id;
  const hash = listRevisions(ctx, id, "a.html", "base")[0]!.hash;
  const before = readFileSync(join(outsideRoot, "canvas.json"), "utf8");
  // The stored root still reads <worktree>/design/app; on disk it now leads outside.
  renameSync(join(worktree, "design"), join(worktree, "design-moved"));
  symlinkSync(join(outsideBase, "design"), join(worktree, "design"));
  const rev = getRev(ctx, id);
  await rejects(callOp(executor, "canvas.board.set", { id, board: "a", expect_rev: rev, title: "pwned" }), "not_allowed");
  await rejects(callOp(executor, "canvas.board.restore", { id, board: "a", hash, expect_rev: rev }), "not_allowed");
  await rejects(callOp(executor, "canvas.project.export", { id, out: join(worktree, "leak") }), "not_allowed");
  expect(readFileSync(join(outsideRoot, "canvas.json"), "utf8")).toBe(before);
  expect(readFileSync(join(outsideRoot, "a.html"), "utf8")).toBe("<p>outside</p>");
  expect(existsSync(join(worktree, "leak"))).toBe(false);
});

const getRev = (ctx: Ctx, id: string): number =>
  (new Database(join(ctx.pacerHome, "state", "tasks.db"), { readonly: true })
    .query<{ rev: number }, [string]>("SELECT rev FROM canvas_projects WHERE id = ?").get(id)!).rev;

test("two creates of one folder: one wins, the other gets conflict", async () => {
  const ctx = fakeCtx();
  const path = join(realpathSync(tmpDir()), "design", "race");
  const results = await Promise.allSettled([
    callOp(ctx, "canvas.project.create", { path, name: "One" }, HUMAN),
    callOp(ctx, "canvas.project.create", { path, name: "Two" }, HUMAN),
  ]);
  expect(results.filter(r => r.status === "fulfilled")).toHaveLength(1);
  const failed = results.find(r => r.status === "rejected") as PromiseRejectedResult;
  expect((failed.reason as { code: string }).code).toBe("conflict");
});

test("restore accepts only revisions recorded in the base view", async () => {
  const { ctx, id, root } = await fixture();
  const bytes = new TextEncoder().encode("<p>from a task</p>");
  const hash = createHash("sha256").update(bytes).digest("hex");
  recordRevision(ctx, { projectId: id, view: "task:t-20261207-000000-abcd", file: "a.html", hash, author: "codex", at: Date.now() }, bytes);
  const rev = (await callOp(ctx, "canvas.project.get", { id }) as Got).project.rev;
  await rejects(callOp(ctx, "canvas.board.restore", { id, board: "a", hash, expect_rev: rev }), "not_found");
  expect(readFileSync(join(root, "a.html"), "utf8")).toBe("<p>a one</p>");
});

test("restore into a board folder that is gone is a typed not_found", async () => {
  const ctx = fakeCtx();
  const root = join(realpathSync(tmpDir()), "design", "app");
  mkdirSync(join(root, "sub"), { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", boards: [{ ...entry("c"), file: "sub/c.html" }] }));
  writeFileSync(join(root, "sub", "c.html"), "<p>c</p>");
  const state = await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState;
  const id = state.project.id;
  const hash = listRevisions(ctx, id, "sub/c.html", "base")[0]!.hash;
  rmSync(join(root, "sub"), { recursive: true });
  const rev = (await callOp(ctx, "canvas.project.get", { id }) as Got).project.rev;
  await rejects(callOp(ctx, "canvas.board.restore", { id, board: "c", hash, expect_rev: rev }), "not_found");
});

test("export copies a 6 MiB asset (assets have their own 64 MiB cap)", async () => {
  const { ctx, root, id } = await fixture();
  const big = Buffer.alloc(6 * 1024 * 1024, 7);
  writeFileSync(join(root, "system", "photo.png"), big);
  const out = join(realpathSync(tmpDir()), "export");
  const result = await callOp(ctx, "canvas.project.export", { id, out }) as { files: number };
  expect(result.files).toBe(6);
  expect(statSync(join(out, "system", "photo.png")).size).toBe(big.length);
});

test("the client-side check never creates the canvas tables", () => {
  const ctx = fakeCtx();
  const worktree = realpathSync(tmpDir());
  const task = createTask(ctx, { brief: { goal: "design", repo: worktree }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, task.id, t => { t.state = "running"; t.worktree = worktree; });
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task.id } };
  const db = join(ctx.pacerHome, "state", "tasks.db");
  const tables = () => new Database(db, { readonly: true }).query<{ name: string }, []>("SELECT name FROM sqlite_master WHERE name LIKE 'canvas_%'").all();
  expect(tables()).toEqual([]);
  assertCallerCanInvoke(executor, "canvas.board.list", { id: "cnv_aaaaaaaaaa" });
  assertCallerCanInvoke(executor, "canvas.project.get", { id: "cnv_aaaaaaaaaa" });
  expect(tables()).toEqual([]);
});

test("project state and the canvas_project event carry the index's sections and the base checkout's branch", async () => {
  const ctx = fakeCtx();
  const top = realpathSync(tmpDir());
  expect(Bun.spawnSync(["git", "init", "-q", "-b", "design/signup", top]).exitCode).toBe(0);
  const root = join(top, "design");
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "App", sections: [{ id: "sign-in", title: "Sign in" }], boards: [entry("a", { section: "sign-in" })] }));
  writeFileSync(join(root, "a.html"), "<p>a</p>");
  const opened = await callOp(ctx, "canvas.project.open", { path: root }, HUMAN) as ProjectState;
  const got = await callOp(ctx, "canvas.project.get", { id: opened.project.id }) as Got;
  expect(got.sections).toEqual([{ id: "sign-in", title: "Sign in" }]);
  expect(got.branch).toBe("design/signup");
  const project = eventsSince(ctx, 0, 3).events.filter(e => e.type === "canvas_project").at(-1)!.data as Record<string, unknown>;
  expect(project).toMatchObject({ id: opened.project.id, sections: [{ id: "sign-in", title: "Sign in" }], branch: "design/signup" });
});

test("a project outside git has no branch and an index without sections has none", async () => {
  const { ctx, id } = await fixture();
  const got = await callOp(ctx, "canvas.project.get", { id }) as Got;
  expect(got.sections).toEqual([]);
  expect(got.branch).toBeNull();
});

// ---- Final-review fix wave ----

test("restore refuses a torn revision blob before touching the board file (F-M1)", async () => {
  const { ctx, root, id } = await fixture();
  const first = listRevisions(ctx, id, "a.html", "base")[0]!;
  writeFileSync(join(root, "a.html"), "<p>a two</p>");
  const rev = (await callOp(ctx, "canvas.project.get", { id }) as Got).project.rev;
  // The blob of the first revision is cut short on disk.
  writeFileSync(join(ctx.pacerHome, "canvas", "blobs", first.hash.slice(0, 2), first.hash), "");
  expect(readBlob(ctx, first.hash)).toBeNull();
  await rejects(callOp(ctx, "canvas.board.restore", { id, board: "a", hash: first.hash, expect_rev: rev }), "not_found");
  expect(readFileSync(join(root, "a.html"), "utf8")).toBe("<p>a two</p>");
  expect((await callOp(ctx, "canvas.project.get", { id }) as Got).project.rev).toBe(rev);
  // Recording the same content again repairs the blob.
  recordRevision(ctx, { projectId: id, view: "base", file: "a.html", hash: first.hash, author: "file", at: Date.now() }, new TextEncoder().encode("<p>a one</p>"));
  expect(new TextDecoder().decode(readBlob(ctx, first.hash)!)).toBe("<p>a one</p>");
});

test("a non-UTF-8 board exports and restores byte for byte (QA-1)", async () => {
  const { ctx, root, id } = await fixture();
  const bytes = new Uint8Array([0x3c, 0x70, 0x3e, 0xff, 0xfe, 0xc3, 0x28, 0x3c, 0x2f, 0x70, 0x3e]);
  writeFileSync(join(root, "a.html"), bytes);
  const got = await callOp(ctx, "canvas.project.get", { id }) as Got;
  const hash = createHash("sha256").update(bytes).digest("hex");
  expect(got.boards.find(b => b.id === "a")!.hash).toBe(hash);
  writeFileSync(join(root, "a.html"), "<p>later</p>");
  const rev = (await callOp(ctx, "canvas.project.get", { id }) as Got).project.rev;
  await callOp(ctx, "canvas.board.restore", { id, board: "a", hash, expect_rev: rev });
  expect(new Uint8Array(readFileSync(join(root, "a.html")))).toEqual(bytes);
  const out = join(realpathSync(tmpDir()), "export");
  await callOp(ctx, "canvas.project.export", { id, out });
  expect(new Uint8Array(readFileSync(join(out, "a.html")))).toEqual(bytes);
});

test("each listed project says how many of its base boards wait for review and how many are approved", async () => {
  const ctx = fakeCtx();
  const root = join(realpathSync(tmpDir()), "design", "counts");
  mkdirSync(root, { recursive: true });
  for (const id of ["a", "b", "c"]) writeFileSync(join(root, `${id}.html`), `<html>${id}</html>`);
  writeFileSync(join(root, "canvas.json"), JSON.stringify({ v: 1, name: "Counts", boards: [entry("a", { status: "ready" }), entry("b", { status: "ready" }), entry("c")] }));
  await callOp(ctx, "canvas.project.open", { path: root }, HUMAN);
  const listed = await callOp(ctx, "canvas.project.list", {}) as { projects: { name: string; boards: number; ready: number; approved: number }[] };
  expect(listed.projects.find(p => p.name === "Counts")).toMatchObject({ boards: 3, ready: 2, approved: 0 });
});
