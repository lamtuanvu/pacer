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

test("a live run's own worktree is a view, so the boards the person accepted stay on the canvas between steps", async () => {
  const { insertRun, getRun, insertStep, updateRun } = await import("../src/workflow/store");
  const { linkRunProject } = await import("../src/canvas/store");
  const { runWorktreePath } = await import("../src/supervisor/worktree");
  const { runView, runOfView } = await import("../src/canvas/views");
  const ctx = fakeCtx();
  const base = tmpDir();
  const repo = join(base, "repo");
  mkdirSync(join(repo, "src"), { recursive: true });
  writeFileSync(join(repo, "src", "x.ts"), "x");
  git(repo, "init", "-q", "-b", "main");
  git(repo, "add", ".");
  git(repo, "commit", "-q", "-m", "init");
  // The design run's project has no folder in the main checkout yet: its boards live on the run branch.
  const project = openProject(ctx, { root: join(repo, REL), repo, relPath: REL, name: "App" });
  const run = insertRun(ctx, { workflow: "pacer-design/design", version: 1, repo, brief: "B", title: "Design" });
  linkRunProject(ctx, project.id, run.id);
  const runWt = runWorktreePath(ctx, repo, run.id);
  mkdirSync(join(runWt, ".."), { recursive: true });
  git(repo, "worktree", "add", "-q", "-b", `pacer/run-${run.id}`, runWt);
  mkdirSync(join(runWt, REL), { recursive: true });
  writeFileSync(join(runWt, REL, "canvas.json"), index([entry("a")]));
  writeFileSync(join(runWt, REL, "a.html"), "<p>variant a, chosen</p>");

  const view = runView(run.id);
  expect(runOfView(view)).toBe(run.id);
  expect(discoverViews(ctx, project).map(v => v.view)).toEqual(["base", view]);
  let { state } = scanProject(ctx, project.id);
  expect(state.boards.map(b => `${b.view}/${b.id}`)).toEqual([`${view}/a`]);
  expect(state.boards[0]).toMatchObject({ incoming: true, author: "run" });
  // Once the log knows the agent that drew this content in its task's view, the run's copy names it (frame 05: the board's agent, not "the run").
  {
    const { recordRevision } = await import("../src/canvas/store");
    const { createHash } = await import("node:crypto");
    const html = "<p>variant a, chosen</p>";
    recordRevision(ctx, { projectId: project.id, view: "task:tsk_varianta", file: "a.html", hash: createHash("sha256").update(html).digest("hex"), author: "claude-code", at: ctx.now }, new TextEncoder().encode(html));
    expect(scanProject(ctx, project.id).state.boards[0]).toMatchObject({ view, author: "claude-code" });
  }

  // The next step's worktree starts from the run branch: its identical copy is the one shown, so comments reach that agent.
  const stepWt = join(base, "step");
  git(runWt, "add", ".");
  git(runWt, "commit", "-q", "-m", "chosen");
  git(repo, "worktree", "add", "-q", "-b", "step", stepWt, `pacer/run-${run.id}`);
  const created = createTask(ctx, { brief: { goal: "critique", repo }, kind: null, requestedExecutor: null, timeoutS: 600 });
  const task = updateTask(ctx, created.id, t => { t.state = "running"; t.executor = "codex"; t.worktree = stepWt; });
  insertStep(ctx, { runId: run.id, stepId: "critique", attempt: 1, taskId: task.id, status: "running" });
  ({ state } = scanProject(ctx, project.id));
  expect(state.boards.map(b => `${b.view}/${b.id}`)).toEqual([`task:${task.id}/a`]);

  // A run that was stopped leaves no view; one that ended done keeps its approved design as a view (test/pacer-design-run-merge.test.ts).
  updateTask(ctx, task.id, t => { t.state = "done"; t.review = { accepted: true, kind: null, note: null, at: ctx.now }; t.resolved = "reviewed"; });
  updateRun(ctx, run.id, getRun(ctx, run.id)!.rev, { status: "stopped" });
  expect(discoverViews(ctx, project).map(v => v.view)).toEqual(["base"]);
});

test("a board of one design run shows once, from its newest copy, however many of the run's step worktrees hold it", async () => {
  const { insertRun, insertStep, updateStep } = await import("../src/workflow/store");
  const { linkRunProject } = await import("../src/canvas/store");
  const { runWorktreePath } = await import("../src/supervisor/worktree");
  const { runView } = await import("../src/canvas/views");
  const ctx = fakeCtx();
  const base = tmpDir();
  const repo = join(base, "repo");
  mkdirSync(join(repo, "src"), { recursive: true });
  writeFileSync(join(repo, "src", "x.ts"), "x");
  git(repo, "init", "-q", "-b", "main");
  git(repo, "add", ".");
  git(repo, "commit", "-q", "-m", "init");
  const project = openProject(ctx, { root: join(repo, REL), repo, relPath: REL, name: "App" });
  const run = insertRun(ctx, { workflow: "pacer-design/design", version: 1, repo, brief: "B", title: "Design" });
  linkRunProject(ctx, project.id, run.id);
  // The run branch holds the chosen variant.
  const runWt = runWorktreePath(ctx, repo, run.id);
  mkdirSync(join(runWt, ".."), { recursive: true });
  git(repo, "worktree", "add", "-q", "-b", `pacer/run-${run.id}`, runWt);
  mkdirSync(join(runWt, REL), { recursive: true });
  writeFileSync(join(runWt, REL, "canvas.json"), index([entry("a")]));
  writeFileSync(join(runWt, REL, "a.html"), "<p>chosen</p>");
  git(runWt, "add", ".");
  git(runWt, "commit", "-q", "-m", "chosen");
  // A step worktree of the run, from its branch: a variant before the choice is a different board and keeps its own copy.
  const stepTask = (name: string, stepId: string, status: "running" | "done", o: { branch?: string; html?: string } = {}) => {
    ctx.now += 10;
    const wt = join(base, name);
    git(repo, "worktree", "add", "-q", "-b", name, wt, `pacer/run-${run.id}`);
    if (o.html) writeFileSync(join(wt, REL, "a.html"), o.html);
    const created = createTask(ctx, { brief: { goal: stepId, repo }, kind: null, requestedExecutor: null, timeoutS: 600 });
    const task = updateTask(ctx, created.id, t => { t.state = status; t.executor = "claude-code"; t.worktree = wt; });
    insertStep(ctx, { runId: run.id, stepId, attempt: 1, taskId: task.id, status: status === "running" ? "running" : "done", ...(o.branch ? { branch: o.branch } : {}) });
    return task;
  };
  const shown = () => scanProject(ctx, project.id).state.boards.map(b => `${b.view}/${b.id}`).sort();
  const critique = stepTask("critique", "critique", "done");
  // The critique reported; nothing is at work: the run's own copy is the newest.
  expect(shown()).toEqual([`${runView(run.id)}/a`]);
  // The revision is at work and changed the board: its copy alone shows, not the critique's or the run's.
  const revise = stepTask("revise", "revise", "running", { html: "<p>revised</p>" });
  expect(shown()).toEqual([`task:${revise.id}/a`]);
  // Parked for the person's accept, it is still the newest.
  updateStep(ctx, { runId: run.id, stepId: "revise", attempt: 1 }, { status: "waiting" });
  expect(shown()).toEqual([`task:${revise.id}/a`]);
  // A variant's own view is not folded into the run's copies.
  const variant = stepTask("variant", "variants", "running", { branch: "c", html: "<p>variant c</p>" });
  expect(shown()).toEqual([`task:${revise.id}/a`, `task:${variant.id}/a`].sort());
  expect(critique.id).toBeDefined();
});

test("S4: when a design run ends done, the project's older done design run loses its worktree (its branch stays); a live run and the newest keep theirs", async () => {
  const { insertRun, getRun, setRunBranch, updateRun } = await import("../src/workflow/store");
  const { linkRunProject } = await import("../src/canvas/store");
  const { runWorktreePath } = await import("../src/supervisor/worktree");
  const { runView } = await import("../src/canvas/views");
  const { pruneOlderDesigns } = await import("../src/workflow/cleanup");
  const { realRun } = await import("./helpers");
  const { existsSync } = await import("node:fs");
  const ctx = fakeCtx({ run: realRun });
  const base = tmpDir();
  const repo = join(base, "repo");
  mkdirSync(join(repo, "src"), { recursive: true });
  writeFileSync(join(repo, "src", "x.ts"), "x");
  git(repo, "init", "-q", "-b", "main");
  git(repo, "add", ".");
  git(repo, "commit", "-q", "-m", "init");
  const project = openProject(ctx, { root: join(repo, REL), repo, relPath: REL, name: "App" });
  const designRun = (status: "done" | "running") => {
    const run = insertRun(ctx, { workflow: "pacer-design/design", version: 2, repo, brief: "B", title: "Design" });
    git(repo, "branch", `pacer/run-${run.id}`);
    setRunBranch(ctx, run.id, { branch: `pacer/run-${run.id}`, base_ref: "main", base_sha: "x" });
    const wt = runWorktreePath(ctx, repo, run.id);
    mkdirSync(join(wt, ".."), { recursive: true });
    git(repo, "worktree", "add", "-q", wt, `pacer/run-${run.id}`);
    mkdirSync(join(wt, REL), { recursive: true });
    writeFileSync(join(wt, REL, "canvas.json"), index([entry("a")]));
    writeFileSync(join(wt, REL, "a.html"), `<p>${run.id}</p>`);
    linkRunProject(ctx, project.id, run.id);
    ctx.now += 10;
    if (status === "done") updateRun(ctx, run.id, getRun(ctx, run.id)!.rev, { status: "done" });
    return { run: getRun(ctx, run.id)!, wt };
  };
  const older = designRun("done"), live = designRun("running"), newer = designRun("done");
  // R3: a run whose review approved none of its boards leaves the previous design where it is.
  expect(await pruneOlderDesigns(ctx, newer.run)).toEqual([]);
  expect(existsSync(older.wt)).toBe(true);
  const { recordRunApproval } = await import("../src/canvas/store");
  recordRunApproval(ctx, project.id, runView(newer.run.id), "a", "0".repeat(64));
  expect(await pruneOlderDesigns(ctx, newer.run)).toEqual([older.run.id]);
  expect(existsSync(older.wt)).toBe(false);
  expect(existsSync(newer.wt)).toBe(true);
  expect(existsSync(live.wt)).toBe(true);
  // The older run's branch stays.
  expect(Bun.spawnSync(["git", "-C", repo, "rev-parse", "--verify", `pacer/run-${older.run.id}`]).exitCode).toBe(0);
  expect(discoverViews(ctx, project).map(v => v.view).sort()).toEqual(["base", runView(live.run.id), runView(newer.run.id)].sort());
});
