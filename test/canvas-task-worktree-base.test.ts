// A project opened from a task's worktree keeps the main checkout's copy as its base view (spec: view rules): the worktree is that
// task's view. Live, a design run's system step made the project in its worktree, the worktree was removed after its accept, and the
// canvas said "This view's folder is missing" for the rest of the run. A base folder that was never there yet is empty, not missing.
import { expect, test } from "bun:test";
import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import type { ProjectState } from "../src/canvas/scan";
import { createTask, updateTask } from "../src/tasks/store";
import type { Ctx } from "../src/types";
import { fakeCtx, tmpDir } from "./helpers";

const REL = "design/sign-in";
const git = (cwd: string, ...args: string[]) => {
  const r = Bun.spawnSync(["git", "-c", "user.email=t@t", "-c", "user.name=t", "-c", "commit.gpgsign=false", ...args], { cwd });
  if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr.toString()}`);
};

/** A main checkout without the project, and a task (running) whose worktree will hold it. */
function world() {
  const ctx = fakeCtx();
  const base = realpathSync(tmpDir());
  const main = join(base, "repo");
  mkdirSync(main, { recursive: true });
  writeFileSync(join(main, "README"), "x");
  git(main, "init", "-q", "-b", "main");
  git(main, "add", ".");
  git(main, "commit", "-q", "-m", "init");
  const wt = join(base, "wt-system");
  git(main, "worktree", "add", "-q", "-b", "system", wt);
  const task = createTask(ctx, { brief: { goal: "system", repo: main }, kind: "docs", requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, task.id, t => { t.state = "running"; t.executor = "claude-code"; t.worktree = wt; });
  const executor: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task.id } };
  return { ctx, main, wt, task, executor, mainProject: join(main, REL), wtProject: join(wt, REL) };
}

const get = (ctx: Ctx, id: string) => callOp(ctx, "canvas.project.get", { id }, { participant: "human" }) as Promise<ProjectState>;

test("a step creates its project in its worktree: the base is the main checkout's copy, the worktree is the task's view", async () => {
  const w = world();
  const created = await callOp(w.executor, "canvas.project.create", { path: w.wtProject, name: "Sign in" }) as ProjectState;
  expect(created.project.root).toBe(w.mainProject);
  expect(created.project.relPath).toBe(REL);
  const person = await get(w.ctx, created.project.id);
  expect(person.views.map(v => [v.view, v.state])).toEqual([["base", "ok"], [`task:${w.task.id}`, "ok"]]);
  expect(person.project.indexError).toBeNull();
});

test("after the step's worktree is gone, the base is still there (empty until published), not missing", async () => {
  const w = world();
  const created = await callOp(w.executor, "canvas.project.create", { path: w.wtProject, name: "Sign in" }) as ProjectState;
  writeFileSync(join(w.wtProject, "canvas.json"), JSON.stringify({ v: 1, name: "Sign in", boards: [{ id: "home", file: "home.html", title: "Home", x: 0, y: 0, w: 400, h: 300, status: "draft" }] }));
  writeFileSync(join(w.wtProject, "home.html"), "<p>home</p>");
  await get(w.ctx, created.project.id);
  // Accepted and cleaned up, as the run does with its system step.
  updateTask(w.ctx, w.task.id, t => { t.state = "done"; t.review = { accepted: true, kind: null, note: null, at: w.ctx.now }; t.resolved = "reviewed"; });
  git(w.main, "worktree", "remove", "--force", w.wt);
  const after = await get(w.ctx, created.project.id);
  expect(after.views.find(v => v.view === "base")!.state).toBe("ok");
  expect(after.project.indexError).toBeNull();
  // Once the work reaches the main checkout, the same base shows it.
  mkdirSync(w.mainProject, { recursive: true });
  writeFileSync(join(w.mainProject, "canvas.json"), JSON.stringify({ v: 1, name: "Sign in", boards: [{ id: "home", file: "home.html", title: "Home", x: 0, y: 0, w: 400, h: 300, status: "draft" }] }));
  writeFileSync(join(w.mainProject, "home.html"), "<p>home</p>");
  const merged = await get(w.ctx, created.project.id);
  expect(merged.boards.map(b => `${b.view}/${b.id}`)).toEqual(["base/home"]);
  // A base that had content and then went away is missing, as before.
  Bun.spawnSync(["rm", "-rf", w.mainProject]);
  expect((await get(w.ctx, created.project.id)).views.find(v => v.view === "base")!.state).toBe("missing");
});

test("the person opening the folder in a task's worktree gets the same project, based on the main checkout", async () => {
  const w = world();
  mkdirSync(w.wtProject, { recursive: true });
  writeFileSync(join(w.wtProject, "canvas.json"), JSON.stringify({ v: 1, name: "Sign in", boards: [] }));
  const opened = await callOp(w.ctx, "canvas.project.open", { path: w.wtProject }, { participant: "human" }) as ProjectState;
  expect(opened.project.root).toBe(w.mainProject);
  expect(opened.views.map(v => v.view)).toEqual(["base", `task:${w.task.id}`]);
  const again = await callOp(w.executor, "canvas.project.open", { path: w.wtProject }) as ProjectState;
  expect(again.project.id).toBe(opened.project.id);
});
