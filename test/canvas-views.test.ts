import { expect, test } from "bun:test";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, tmpDir } from "./helpers";
import { listRevisions, openProject } from "../src/canvas/store";
import { scanProject } from "../src/canvas/scan";
import { discoverViews } from "../src/canvas/views";
import { createTask, updateTask } from "../src/tasks/store";
import type { BoardEntry } from "../src/canvas/schema";
import type { Ctx } from "../src/types";

const git = (cwd: string, ...args: string[]) => {
  const r = Bun.spawnSync(["git", "-c", "user.email=t@t", "-c", "user.name=t", "-c", "commit.gpgsign=false", ...args], { cwd });
  if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr.toString()}`);
};
const entry = (id: string): BoardEntry => ({ id, file: `${id}.html`, title: id, x: 0, y: 0, w: 400, h: 300, status: "draft" });
const index = (boards: BoardEntry[]) => JSON.stringify({ v: 1, name: "App", boards });
const REL = "design/app";

function repoWithTask(ctx: Ctx, o: { state?: "running" | "done"; reviewed?: boolean } = {}) {
  const base = tmpDir();
  const repo = join(base, "repo");
  const project = join(repo, REL);
  mkdirSync(project, { recursive: true });
  writeFileSync(join(project, "canvas.json"), index([entry("a"), entry("b")]));
  writeFileSync(join(project, "a.html"), "<p>a base</p>");
  writeFileSync(join(project, "b.html"), "<p>b</p>");
  git(repo, "init", "-q", "-b", "main");
  git(repo, "add", ".");
  git(repo, "commit", "-q", "-m", "init");
  const wt = join(base, "wt");
  git(repo, "worktree", "add", "-q", "-b", "task", wt);
  const wtProject = join(wt, REL);
  writeFileSync(join(wtProject, "a.html"), "<p>a from the task</p>");
  writeFileSync(join(wtProject, "c.html"), "<p>c new</p>");
  writeFileSync(join(wtProject, "canvas.json"), index([entry("a"), entry("b"), entry("c")]));

  const created = createTask(ctx, { brief: { goal: "design", repo }, kind: null, requestedExecutor: null, timeoutS: 600 });
  const task = updateTask(ctx, created.id, t => {
    t.state = o.state ?? "running";
    t.executor = "codex";
    t.worktree = wt;
    if (o.reviewed) { t.review = { accepted: true, kind: null, note: null, at: ctx.now }; t.resolved = "reviewed"; }
  });
  const row = openProject(ctx, { root: project, repo, relPath: REL, name: "App" });
  return { repo, wt, task, project: row };
}

test("a running task's worktree is a view; differing and new boards are incoming, identical ones listed once", () => {
  const ctx = fakeCtx();
  const { wt, task, project } = repoWithTask(ctx);
  const views = discoverViews(ctx, project);
  expect(views.map(v => v.view)).toEqual(["base", `task:${task.id}`]);
  expect(views[1]).toMatchObject({ root: join(wt, REL), taskId: task.id, state: "ok" });

  const { state } = scanProject(ctx, project.id);
  const key = (b: { id: string; view: string }) => `${b.view}/${b.id}`;
  expect(state.boards.map(key).sort()).toEqual(["base/a", "base/b", `task:${task.id}/a`, `task:${task.id}/c`].sort());
  const incomingA = state.boards.find(b => b.view === `task:${task.id}` && b.id === "a")!;
  expect(incomingA).toMatchObject({ incoming: true, author: "codex" });
  expect(state.boards.find(b => b.view === "base" && b.id === "a")).toMatchObject({ incoming: false });
  expect(state.boards.filter(b => b.id === "b")).toHaveLength(1);

  const revs = listRevisions(ctx, project.id, "a.html", `task:${task.id}`);
  expect(revs).toHaveLength(1);
  expect(revs[0]!.author).toBe("codex");
  expect(listRevisions(ctx, project.id, "b.html", `task:${task.id}`)).toEqual([]);
});

test("a finished, unreviewed task still counts; a reviewed one does not", () => {
  const ctx = fakeCtx();
  const pending = repoWithTask(ctx, { state: "done" });
  expect(discoverViews(ctx, pending.project).map(v => v.view)).toEqual(["base", `task:${pending.task.id}`]);
  const ctx2 = fakeCtx();
  const reviewed = repoWithTask(ctx2, { state: "done", reviewed: true });
  expect(discoverViews(ctx2, reviewed.project).map(v => v.view)).toEqual(["base"]);
});

test("a removed worktree marks the task view missing and does not throw", () => {
  const ctx = fakeCtx();
  const { wt, task, project } = repoWithTask(ctx);
  scanProject(ctx, project.id);
  rmSync(wt, { recursive: true, force: true });
  const views = discoverViews(ctx, project);
  expect(views.find(v => v.view === `task:${task.id}`)).toMatchObject({ state: "missing" });
  const { state } = scanProject(ctx, project.id);
  expect(state.views.find(v => v.view === `task:${task.id}`)?.state).toBe("missing");
  expect(state.boards.every(b => b.view === "base")).toBe(true);
});

test("a task in another repository is not a view", () => {
  const ctx = fakeCtx();
  const { project } = repoWithTask(ctx);
  const other = join(tmpDir(), "other");
  mkdirSync(other);
  git(other, "init", "-q", "-b", "main");
  const created = createTask(ctx, { brief: { goal: "x", repo: other }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, created.id, t => { t.state = "running"; t.worktree = other; });
  expect(discoverViews(ctx, project).map(v => v.taskId).filter(Boolean)).toHaveLength(1);
});

test("a worktree without the project folder is skipped; a gone worktree never seen is skipped", () => {
  const ctx = fakeCtx();
  const { repo, project } = repoWithTask(ctx);
  const bare = join(tmpDir(), "bare-wt");
  git(repo, "worktree", "add", "-q", "--detach", bare);
  rmSync(join(bare, "design"), { recursive: true, force: true });
  const a = createTask(ctx, { brief: { goal: "other work", repo }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, a.id, t => { t.state = "running"; t.worktree = bare; });
  const goneWt = join(tmpDir(), "never-existed");
  const b = createTask(ctx, { brief: { goal: "gone", repo }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, b.id, t => { t.state = "running"; t.worktree = goneWt; });
  const views = discoverViews(ctx, project).map(v => v.view);
  expect(views).not.toContain(`task:${a.id}`);
  expect(views).not.toContain(`task:${b.id}`);
  expect(views).toHaveLength(2);
});

test("two tasks with the same new board both show it as incoming", () => {
  const ctx = fakeCtx();
  const { repo, wt, task, project } = repoWithTask(ctx);
  const wt2 = join(tmpDir(), "wt2");
  git(repo, "worktree", "add", "-q", "-b", "task2", wt2);
  writeFileSync(join(wt2, REL, "c.html"), "<p>c new</p>");
  writeFileSync(join(wt2, REL, "canvas.json"), index([entry("a"), entry("b"), entry("c")]));
  const t2 = createTask(ctx, { brief: { goal: "design 2", repo }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, t2.id, t => { t.state = "needs_input"; t.executor = "claude-code"; t.worktree = wt2; });
  expect(wt).not.toBe(wt2);
  const { state } = scanProject(ctx, project.id);
  const c = state.boards.filter(b => b.id === "c");
  expect(c.map(b => [b.view, b.author]).sort()).toEqual([[`task:${task.id}`, "codex"], [`task:${t2.id}`, "claude-code"]].sort());
  expect(c.every(b => b.incoming)).toBe(true);
});

test("a task view whose canvas.json breaks says so and keeps its own last good entries (I2)", () => {
  const ctx = fakeCtx();
  const { wt, task, project } = repoWithTask(ctx);
  const view = `task:${task.id}`;
  expect(scanProject(ctx, project.id).state.boards.filter(b => b.view === view).map(b => b.id).sort()).toEqual(["a", "c"]);
  writeFileSync(join(wt, REL, "canvas.json"), "{ broken");
  const { state } = scanProject(ctx, project.id);
  expect(state.views.find(v => v.view === view)!.indexError).toMatch(/not valid JSON/);
  // Its own last good entries, not base's: the new board c stays incoming.
  expect(state.boards.filter(b => b.view === view).map(b => b.id).sort()).toEqual(["a", "c"]);
  expect(state.views.find(v => v.view === "base")!.indexError).toBeNull();
});
