// Project identity across checkouts (ruling R19) and the executor's view of a project (S-M-2).
import { expect, test } from "bun:test";
import { mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import type { ProjectState } from "../src/canvas/scan";
import { openProject } from "../src/canvas/store";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";

const HUMAN = { participant: "human" };
const REL = "design/app";
const entry = (id: string) => ({ id, file: `${id}.html`, title: id, x: 0, y: 0, w: 400, h: 300, status: "draft" });
const index = (ids: string[]) => JSON.stringify({ v: 1, name: "App", boards: ids.map(entry) });

const git = (cwd: string, ...args: string[]) => {
  const r = Bun.spawnSync(["git", "-c", "user.email=t@t", "-c", "user.name=t", "-c", "commit.gpgsign=false", ...args], { cwd });
  if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr.toString()}`);
};

/** A repository whose main checkout has design/app, and a linked worktree "side" with a changed and a new board. */
function repo(o: { mainHasProject?: boolean } = {}) {
  const base = realpathSync(tmpDir());
  const main = join(base, "repo");
  mkdirSync(main, { recursive: true });
  writeFileSync(join(main, "README"), "x");
  if (o.mainHasProject !== false) {
    mkdirSync(join(main, REL), { recursive: true });
    writeFileSync(join(main, REL, "canvas.json"), index(["a"]));
    writeFileSync(join(main, REL, "a.html"), "<p>a main</p>");
  }
  git(main, "init", "-q", "-b", "main");
  git(main, "add", ".");
  git(main, "commit", "-q", "-m", "init");
  const side = join(base, "side");
  git(main, "worktree", "add", "-q", "-b", "side", side);
  mkdirSync(join(side, REL), { recursive: true });
  writeFileSync(join(side, REL, "canvas.json"), index(["a", "b"]));
  writeFileSync(join(side, REL, "a.html"), "<p>a side</p>");
  writeFileSync(join(side, REL, "b.html"), "<p>b side</p>");
  return { main, side, mainProject: join(main, REL), sideProject: join(side, REL) };
}

const open = (ctx: Ctx, path: string, deps: Record<string, unknown> = HUMAN) => callOp(ctx, "canvas.project.open", { path }, deps) as Promise<ProjectState>;

test("the same folder opened from the main checkout and a linked worktree is one project with the main copy as base", async () => {
  const ctx = fakeCtx();
  const { mainProject, sideProject } = repo();
  const fromSide = await open(ctx, sideProject);
  const fromMain = await open(ctx, mainProject);
  expect(fromSide.project.id).toBe(fromMain.project.id);
  expect(fromMain.project.root).toBe(mainProject);
  expect(fromMain.project.relPath).toBe(REL);
  // The worktree copy is a plain extra view; its changed and new boards are incoming.
  const views = fromMain.views.map(v => v.view);
  expect(views).toEqual(["base", "checkout:side"]);
  const incoming = fromMain.boards.filter(b => b.incoming).map(b => `${b.view}/${b.id}`).sort();
  expect(incoming).toEqual(["checkout:side/a", "checkout:side/b"]);
  expect(fromMain.boards.find(b => b.incoming)!.author).toBe("checkout");
  const listed = await callOp(ctx, "canvas.project.list", {}) as { projects: { id: string }[] };
  expect(listed.projects.map(p => p.id)).toEqual([fromMain.project.id]);
});

test("a project first opened in a worktree moves its base to the main checkout once the folder exists there", async () => {
  const ctx = fakeCtx();
  const { main, mainProject, sideProject } = repo({ mainHasProject: false });
  const first = await open(ctx, sideProject);
  expect(first.project.root).toBe(sideProject);
  expect(first.views.map(v => v.view)).toEqual(["base"]);
  // The work is merged: the main checkout now has the folder.
  mkdirSync(join(main, REL), { recursive: true });
  writeFileSync(join(main, REL, "canvas.json"), index(["a", "b"]));
  writeFileSync(join(main, REL, "a.html"), "<p>a side</p>");
  writeFileSync(join(main, REL, "b.html"), "<p>b side</p>");
  const later = await callOp(ctx, "canvas.project.get", { id: first.project.id }) as ProjectState;
  expect(later.project.root).toBe(mainProject);
  expect(later.views.map(v => [v.view, v.state])).toEqual([["base", "ok"], ["checkout:side", "ok"]]);
  // Identical content in the old folder is not incoming.
  expect(later.boards.filter(b => b.incoming)).toEqual([]);
  expect((await open(ctx, mainProject)).project.id).toBe(first.project.id);
});

test("rows opened per checkout before identity was recorded are listed once", async () => {
  const ctx = fakeCtx();
  const { main, side, mainProject, sideProject } = repo();
  openProject(ctx, { root: mainProject, repo: main, relPath: REL, name: "App" });
  openProject(ctx, { root: sideProject, repo: side, relPath: REL, name: "App" });
  const listed = await callOp(ctx, "canvas.project.list", {}) as { projects: { root: string }[] };
  expect(listed.projects.map(p => p.root)).toEqual([mainProject]);
});

test("an executor reaches the project through its own worktree copy and sees only base and its own task view", async () => {
  const ctx = fakeCtx();
  const { main, mainProject, sideProject } = repo();
  const other = join(realpathSync(tmpDir()), "other");
  git(main, "worktree", "add", "-q", "-b", "other", other);
  writeFileSync(join(other, REL, "a.html"), "<p>a other task</p>");
  const mine = createTask(ctx, { brief: { goal: "design", repo: main }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, mine.id, t => { t.state = "running"; t.executor = "codex"; t.worktree = join(sideProject, "..", ".."); });
  const theirs = createTask(ctx, { brief: { goal: "design", repo: main }, kind: null, requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, theirs.id, t => { t.state = "running"; t.executor = "claude-code"; t.worktree = other; });
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: mine.id } };

  const human = await open(ctx, mainProject);
  expect(human.views.map(v => v.view).sort()).toEqual(["base", `task:${mine.id}`, `task:${theirs.id}`].sort());

  const got = await open(executor, sideProject, {});
  expect(got.project.id).toBe(human.project.id);
  expect(got.views.map(v => v.view)).toEqual(["base", `task:${mine.id}`]);
  expect(got.boards.some(b => b.view === `task:${theirs.id}`)).toBe(false);
  const listed = await callOp(executor, "canvas.project.list", {}) as { projects: { id: string }[] };
  expect(listed.projects.map(p => p.id)).toEqual([human.project.id]);
  await expect(callOp(executor, "canvas.board.revisions", { id: got.project.id, board: "a", view: `task:${theirs.id}` })).rejects.toMatchObject({ code: "not_found" });

  // Its writes go to its own worktree's canvas.json; the main checkout is untouched.
  const before = readFileSync(join(mainProject, "canvas.json"), "utf8");
  await callOp(executor, "canvas.board.set", { id: got.project.id, board: "b", expect_rev: got.project.rev, title: "B by the task" });
  expect(readFileSync(join(mainProject, "canvas.json"), "utf8")).toBe(before);
  expect(JSON.parse(readFileSync(join(sideProject, "canvas.json"), "utf8")).boards.find((b: { id: string }) => b.id === "b").title).toBe("B by the task");
});

/** A repository whose main checkout has a tracked folder `docs` without canvas.json, and a linked worktree "side". */
function repoWithPlainFolder() {
  const base = realpathSync(tmpDir());
  const main = join(base, "repo");
  mkdirSync(join(main, "docs"), { recursive: true });
  writeFileSync(join(main, "docs", "notes.txt"), "x");
  writeFileSync(join(main, "README"), "x");
  git(main, "init", "-q", "-b", "main");
  git(main, "add", ".");
  git(main, "commit", "-q", "-m", "init");
  const side = join(base, "side");
  git(main, "worktree", "add", "-q", "-b", "side", side);
  return { main, side };
}

// "docs" exists in the main checkout without canvas.json; "" is the repository root, which always exists there.
for (const rel of ["docs", ""]) {
  test(`a project created in a worktree keeps its own folder as base when the main checkout's ${rel ? "folder" : "root"} has no canvas.json`, async () => {
    const ctx = fakeCtx();
    const { main, side } = repoWithPlainFolder();
    const folder = rel ? join(side, rel) : side;
    const created = await callOp(ctx, "canvas.project.create", { path: folder, name: "New" }, HUMAN) as ProjectState;
    expect(created.project.root).toBe(folder);
    expect(created.project.root).not.toBe(rel ? join(main, rel) : main);
    expect(created.project.indexError).toBeNull();
    // A board added in the folder shows in the base, and a person can edit it.
    writeFileSync(join(folder, "canvas.json"), index(["a"]));
    writeFileSync(join(folder, "a.html"), "<p>a</p>");
    const got = await callOp(ctx, "canvas.project.get", { id: created.project.id }) as ProjectState;
    expect(got.project.root).toBe(folder);
    expect(got.boards.map(b => `${b.view}/${b.id}`)).toEqual(["base/a"]);
    const set = await callOp(ctx, "canvas.board.set", { id: created.project.id, board: "a", expect_rev: got.project.rev, title: "Renamed" }, HUMAN) as ProjectState;
    expect(set.boards.find(b => b.id === "a")!.title).toBe("Renamed");
  });
}
