// How a design run's chosen variant lands: real git, the real engine and the real review op. Both variants are code steps that wait unmerged;
// accepting one merges it into the run branch; accepting the other is refused; rejecting and skipping it lets the join settle without its boards;
// nothing reaches the base branch until the run is published.
import { expect, test } from "bun:test";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, gitRepo, realRun, tmpDir } from "./helpers";
import * as tasks from "../src/core/tasks";
import { gitInfo } from "../src/core/git";
import { addThread, listThreads } from "../src/canvas/comments";
import { AUTHOR_DISMISSED, SECOND_VARIANT_REFUSED, isDismissedVariant, revisionPending } from "../src/canvas/run-link";
import { canvasDatabase, openProject, recordRevision, saveViewIndex } from "../src/canvas/store";
import { createTaskWorktree } from "../src/supervisor/worktree";
import { answerQuestion } from "../src/workflow/questions";
import { createTask, listTasksWhere, readTask, updateTask } from "../src/tasks/store";
import { advanceRuns } from "../src/workflow/tick";
import { recordStepResult, skipFailedStep, startRun, type EngineDeps } from "../src/workflow/engine";
import { parseWorkflow } from "../src/workflow/parse";
import { addDefinition, getRun, listQuestions, stepsOfRun, workflowDatabase } from "../src/workflow/store";
import { createHash } from "node:crypto";

const source = (canvas: string) => `id: t/design-merge
version: 1
steps:
  variants:
    type: fanout
    branches: [a, b]
    each: { type: agent, kind: feature, prompt: "variant {{branch}}", result: { required: [boards] } }
    join: settled
  review:
    type: human
    decision: must
    question: { text: "Approve these designs, or ask for a revise?", kind: approve_revise, link: { canvas: "${canvas}" } }
  revise: { type: agent, kind: feature, prompt: "revise", result: { required: [boards] } }
  done: { type: end }
edges:
  - [variants, review]
  - [review, done, "result.answer == 'approve'"]
  - [review, revise, "result.answer == 'revise'", { max_loops: 3 }]
  - [revise, review, { max_loops: 3 }]
`;

function world() {
  const home = tmpDir();
  const ctx = fakeCtx({ run: realRun, home, pacerHome: join(home, ".pacer"), now: Math.floor(Date.now() / 1000), which: () => "/usr/bin/fake" });
  workflowDatabase(ctx);
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders:\n  codex: {}\n");
  const repo = gitRepo();
  const git = (cwd: string, ...args: string[]) => {
    const r = Bun.spawnSync(["git", "-C", cwd, "-c", "user.email=t@t", "-c", "user.name=t", ...args]);
    if (r.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${r.stderr.toString()}`);
    return r.stdout.toString().trim();
  };
  const delegate: EngineDeps["delegate"] = async (c, input) => createTask(c, {
    brief: input.brief, kind: input.kind ?? null, requestedExecutor: null, timeoutS: 600,
    ...(input.title !== undefined ? { title: input.title } : {}), ...(input.requestId !== undefined ? { requestId: input.requestId } : {}),
  });
  const deps: EngineDeps = { delegate, stopTask: (c, id) => { updateTask(c, id, t => { t.state = "stopped"; }); } };
  const tick = async () => { ctx.now += 6; await advanceRuns(ctx, () => 4242, deps, { skipDefaultPacing: true, pacingMode: "normal" }); };
  const checkout = async (taskId: string) => {
    const task = readTask(ctx, taskId)!;
    if (task.worktree) return task.worktree;
    const info = await gitInfo(ctx.run, repo);
    if ("error" in info) throw new Error(info.error);
    const base = git(repo, "rev-parse", task.brief.base ?? "main");
    const made = await createTaskWorktree(ctx, info, taskId, base);
    if ("error" in made) throw new Error(made.error);
    updateTask(ctx, taskId, t => { t.state = "running"; t.worktree = made.path; t.baseSha = base; });
    return made.path;
  };
  const writeBoards = async (taskId: string, branch: string) => {
    const path = await checkout(taskId);
    mkdirSync(join(path, "design"), { recursive: true });
    // Every variant edits the same index, as the canvas does.
    writeFileSync(join(path, "design/canvas.json"), JSON.stringify({ v: 1, name: "Site", boards: [{ id: `home-${branch}`, file: `home-${branch}.html`, title: branch, x: 0, y: 0, w: 1, h: 1, status: "ready" }] }, null, 2));
    writeFileSync(join(path, `design/home-${branch}.html`), `<html>${branch}</html>`);
    git(path, "add", "-A");
    git(path, "commit", "-q", "-m", `variant ${branch}`);
  };
  const finish = async (taskId: string) => {
    recordStepResult(ctx, taskId, { boards: ["x"] });
    updateTask(ctx, taskId, t => {
      t.state = "done";
      t.result = { status: "done", executor: "codex", model: null, files: "", report: "", backend: "direct", ...(t.worktree ? { worktree: t.worktree } : {}) };
    });
    await tick();
  };
  const show = (ref: string, file: string) => {
    const r = Bun.spawnSync(["git", "-C", repo, "show", `${ref}:${file}`]);
    return r.exitCode === 0 ? r.stdout.toString() : null;
  };
  return { ctx, deps, repo, git, tick, writeBoards, finish, show, checkout };
}

/** A run whose two variants wrote boards, parked unmerged; the project is registered and the canvas knows who wrote what. */
async function bothParked() {
  const w = world();
  const project = openProject(w.ctx, { root: join(w.repo, "design"), repo: w.repo, relPath: "design", name: "Site" });
  const SOURCE = source(project.id);
  const { def, errors } = parseWorkflow(SOURCE);
  expect(errors).toEqual([]);
  addDefinition(w.ctx, def!, SOURCE);
  const run = await startRun(w.ctx, { workflow: "t/design-merge", repo: w.repo, brief: "a site" }, undefined, w.deps);
  const taskOf = (branch: string) => stepsOfRun(w.ctx, run.id).find(s => s.stepId === "variants" && s.branch === branch)!.taskId!;
  const [a, b] = [taskOf("a"), taskOf("b")];
  for (const [task, branch] of [[a, "a"], [b, "b"]] as const) {
    await w.writeBoards(task, branch);
    const html = `<html>${branch}</html>`;
    recordRevision(w.ctx, { projectId: project.id, view: `task:${task}`, file: `home-${branch}.html`, hash: createHash("sha256").update(html).digest("hex"), author: `task:${task}`, at: w.ctx.now }, new TextEncoder().encode(html));
    saveViewIndex(w.ctx, project.id, `task:${task}`, { v: 1, name: "Site", boards: [{ id: `home-${branch}`, file: `home-${branch}.html`, title: branch, x: 0, y: 0, w: 1, h: 1, status: "ready" }] });
    await w.finish(task);
  }
  const stepOf = (branch: string) => stepsOfRun(w.ctx, run.id).find(s => s.stepId === "variants" && s.branch === branch)!;
  const runBranch = getRun(w.ctx, run.id)!.branch!;
  /** The person chooses a: accepts it and rejects b; under `join: settled` the reject settles b's branch, and the review opens. */
  const choose = async () => {
    await tasks.review(w.ctx, a, { verdict: "accept" });
    await w.tick();
    await tasks.review(w.ctx, b, { verdict: "reject" });
    await w.tick();
  };
  return { w, project, run, a, b, stepOf, runBranch, choose };
}

test("the chosen variant reaches the run branch through accept; a second accept is refused; rejecting the unchosen one settles its branch; base is untouched until publish", async () => {
  const { w, run, a, b, stepOf, runBranch } = await bothParked();
  // Both wait unmerged for the person: no review question yet, nothing on the run branch.
  expect([stepOf("a").status, stepOf("b").status]).toEqual(["waiting", "waiting"]);
  expect(listQuestions(w.ctx, run.id, "open")).toEqual([]);
  expect(w.show(runBranch, "design/home-a.html")).toBeNull();
  await tasks.review(w.ctx, a, { verdict: "accept" });
  await w.tick();
  expect(w.show(runBranch, "design/home-a.html")).toContain("a");
  expect(JSON.parse(w.show(runBranch, "design/canvas.json")!).boards[0].id).toBe("home-a");
  // A second accept is refused with a clear message and merges nothing.
  await expect(tasks.review(w.ctx, b, { verdict: "accept" })).rejects.toMatchObject({ code: "conflict", message: SECOND_VARIANT_REFUSED });
  expect(w.show(runBranch, "design/home-b.html")).toBeNull();
  expect(readTask(w.ctx, b)!.review).toBeUndefined();
  // Rejecting b settles its branch (P3-R33): no retry or skip is asked for, and the review opens.
  await tasks.review(w.ctx, b, { verdict: "reject" });
  await w.tick();
  expect(stepOf("b").status).toBe("failed");
  expect(listQuestions(w.ctx, run.id, "open")[0]?.stepId).toBe("review");
  const joined = stepsOfRun(w.ctx, run.id).find(s => s.stepId === "variants" && s.branch === undefined)!;
  // The join names the variant the person did not choose as rejected, so the critique reads it as their decision, not a failure.
  expect(joined.result).toMatchObject({ failedBranches: ["b"], rejectedBranches: ["b"], done: 1 });
  await expect(skipFailedStep(w.ctx, { runId: run.id, stepId: "variants", branch: "b" }, undefined, w.deps)).rejects.toThrow();
  expect(w.show(runBranch, "design/home-b.html")).toBeNull();
  expect(JSON.parse(w.show(runBranch, "design/canvas.json")!).boards.map((x: { id: string }) => x.id)).toEqual(["home-a"]);
  // Nothing has reached the base branch: that is the publish gate's job.
  expect(w.show("main", "design/home-a.html")).toBeNull();
});

test("N6: a rejected variant's open comments close as author dismissed, text kept; the chosen author's stay open", async () => {
  const { w, project, a, b, choose } = await bothParked();
  const onB = addThread(w.ctx, project.id, { board: "home-b", view: `task:${b}`, file: "home-b.html", boardX: 1, boardY: 1 }, "B needs a bigger title", "human").id;
  const onA = addThread(w.ctx, project.id, { board: "home-a", view: `task:${a}`, file: "home-a.html", boardX: 1, boardY: 1 }, "A needs more air", "human").id;
  await choose();
  const closed = listThreads(w.ctx, project.id).find(t => t.id === onB)!;
  expect(closed.state).toBe("resolved");
  expect(closed.comments.map(c => c.text)).toEqual(["B needs a bigger title", AUTHOR_DISMISSED]);
  expect(listThreads(w.ctx, project.id).find(t => t.id === onA)!.state).toBe("open");
  // An open canvas hears of it: the dismissal is published as a comment event (its published revision catches up).
  const published = () => canvasDatabase(w.ctx).query<{ rev: number; published_rev: number | null }, [string]>("SELECT rev, published_rev FROM canvas_threads WHERE id = ?").get(onB)!;
  for (let i = 0; i < 100 && published().published_rev !== published().rev; i++) await Bun.sleep(20);
  expect(published().published_rev).toBe(published().rev);
});

test("N8: a revise answer starts the run's own revision step on the run branch; its accept merges the revised board into the run branch; approval waits for that; a second revision builds on the first", async () => {
  const { w, project, run, runBranch, choose } = await bothParked();
  await choose();
  const reviseTask = (attempt: number) => stepsOfRun(w.ctx, run.id).find(s => s.stepId === "revise" && s.attempt === attempt)?.taskId;
  const round = async (attempt: number, note: string, body: string) => {
    const q = listQuestions(w.ctx, run.id, "open")[0]!;
    expect(q.stepId).toBe("review");
    await answerQuestion(w.ctx, { id: q.id, answer: "revise", note, expectRev: q.rev }, { spawnRunner: () => 4242, engineDeps: w.deps });
    const task = reviseTask(attempt)!;
    expect(task).toBeDefined();
    // The service's delivery worker hands the revise note to the running revision (this harness runs no worker): a note still queued at the
    // next review would hold the approve (Q5).
    { const { listThreads, setDelivery } = await import("../src/canvas/comments");
      setDelivery(w.ctx, listThreads(w.ctx, project.id, { delivery: "queued" }).map(t => t.id), "delivered", { sentTo: `task:${task}` }); }
    // The run's own step, started from the run branch tip: it sees the boards merged so far.
    expect(readTask(w.ctx, task)!.brief.base).toBe(runBranch);
    expect(stepsOfRun(w.ctx, run.id).find(s => s.taskId === task)!.stepId).toBe("revise");
    const path = await w.checkout(task);
    expect(readFileSync(join(path, "design/home-a.html"), "utf8")).toContain(attempt === 1 ? "<html>a</html>" : "revised once");
    writeFileSync(join(path, "design/home-a.html"), body);
    w.git(path, "add", "-A");
    w.git(path, "commit", "-q", "-m", `revision ${attempt}`);
    await w.finish(task);
    // The revision waits for the person's accept: nothing is merged and nothing can be approved yet.
    expect(listQuestions(w.ctx, run.id, "open")).toEqual([]);
    expect(revisionPending(w.ctx, project.id)).toBe(true);
    expect(w.show(runBranch, "design/home-a.html")).not.toContain(body);
    await tasks.review(w.ctx, task, { verdict: "accept" });
    await w.tick();
    // Accepting merged it into the run branch, and only then is the design asked about again.
    expect(w.show(runBranch, "design/home-a.html")).toBe(body);
    expect(revisionPending(w.ctx, project.id)).toBe(false);
    expect(listQuestions(w.ctx, run.id, "open")[0]?.stepId).toBe("review");
  };
  await round(1, "Everything needs more air", "<html>a revised once</html>");
  await round(2, "And a bigger title", "<html>a revised once and twice</html>");
  // Approval now reaches the publish gate with both revisions on the run branch.
  const q = listQuestions(w.ctx, run.id, "open")[0]!;
  await answerQuestion(w.ctx, { id: q.id, answer: "approve", expectRev: q.rev }, { spawnRunner: () => 4242, engineDeps: w.deps });
  expect(w.show(runBranch, "design/home-a.html")).toContain("twice");
  expect(w.show("main", "design/home-a.html")).toBeNull();
});

test("N9: a send-back of a variant dismisses nothing: its threads stay open and it still counts as a live author", async () => {
  const { w, project, b } = await bothParked();
  const onB = addThread(w.ctx, project.id, { board: "home-b", view: `task:${b}`, file: "home-b.html", boardX: 1, boardY: 1 }, "B needs a bigger title", "human").id;
  await tasks.review(w.ctx, b, { verdict: "send_back", note: "again" }, { spawnRunner: () => 4242 }).catch(() => undefined);
  expect(listThreads(w.ctx, project.id).find(t => t.id === onB)!.state).toBe("open");
  expect(isDismissedVariant(w.ctx, b)).toBe(false);
});

test("P3-R33: a reject before the choice settles that branch only; the join waits for the other; rejecting every variant fails the run", async () => {
  const { w, run, a, b, stepOf } = await bothParked();
  await tasks.review(w.ctx, b, { verdict: "reject" });
  await w.tick();
  // b is settled as failed; a still waits for the person, so nothing joins yet and nobody is asked to retry or skip b.
  expect(stepOf("b").status).toBe("failed");
  expect(stepOf("a").status).toBe("waiting");
  expect(stepsOfRun(w.ctx, run.id).some(s => s.stepId === "variants" && s.branch === undefined)).toBe(false);
  expect(getRun(w.ctx, run.id)!.status).not.toBe("failed");
  await tasks.review(w.ctx, a, { verdict: "reject" });
  await w.tick();
  expect(getRun(w.ctx, run.id)!.status).toBe("failed");
});

test("the person's approve ends the design run done and approves the run's boards as they are: the canvas shows them approved on the run's copy after the run, and the person's checkout is untouched", async () => {
  const { awaitTerminalSettle } = await import("../src/workflow/engine");
  const { listApprovals, listRunApprovals } = await import("../src/canvas/store");
  const { projectState } = await import("../src/canvas/scan");
  const { runView } = await import("../src/canvas/views");
  const { runWorktreePath } = await import("../src/supervisor/worktree");
  const { existsSync } = await import("node:fs");
  const { w, project, run, runBranch, choose } = await bothParked();
  await choose();
  const q = listQuestions(w.ctx, run.id, "open")[0]!;
  expect(q.stepId).toBe("review");
  expect(listRunApprovals(w.ctx, project.id, runView(run.id)).size).toBe(0);
  await answerQuestion(w.ctx, { id: q.id, answer: "approve", expectRev: q.rev }, { spawnRunner: () => 4242, engineDeps: w.deps });
  await w.tick();
  expect(getRun(w.ctx, run.id)!.status).toBe("done");
  await awaitTerminalSettle(run.id);
  // One approval, of the chosen board's content on the run branch.
  const sha = createHash("sha256").update("<html>a</html>").digest("hex");
  expect(w.show(runBranch, "design/home-a.html")).toBe("<html>a</html>");
  // The run's approval is of its copy; the person's base approvals are never touched (S1).
  expect([...listRunApprovals(w.ctx, project.id, runView(run.id))]).toEqual([["home-a", sha]]);
  expect([...listApprovals(w.ctx, project.id)]).toEqual([]);
  // The run's copy outlives the run: its approved boards stay on the canvas, approved, from the run's view.
  expect(existsSync(runWorktreePath(w.ctx, w.repo, run.id))).toBe(true);
  const state = projectState(w.ctx, project.id);
  expect(state.boards.map(b => [b.view, b.id, b.status])).toEqual([[runView(run.id), "home-a", "approved"]]);
  // Nothing reached the person's branch or checkout.
  expect(w.show("main", "design/home-a.html")).toBeNull();
  expect(existsSync(join(w.repo, "design/home-a.html"))).toBe(false);
});


test("B2/S1: the approve at review passes the findings gate and approves only the run's own boards; a blocked board stays unapproved and the person is told", async () => {
  const { linkRunProject, listApprovals, listRunApprovals, recordApproval } = await import("../src/canvas/store");
  const { replaceFindings, withIds } = await import("../src/canvas/findings");
  const { readActivity } = await import("../src/activity/log");
  const { runView, discoverViews } = await import("../src/canvas/views");
  const { approveRunBoards } = await import("../src/canvas/run-link");
  const { w, project, run, runBranch, choose } = await bothParked();
  await choose();
  const view = runView(run.id);
  linkRunProject(w.ctx, project.id, run.id);
  const wt = discoverViews(w.ctx, project).find(v => v.view === view)!.root;
  // The run's copy also carries a board the repository already had, which no task of the run drew, and a board identical to base.
  writeFileSync(join(wt, "legacy.html"), "<html>legacy</html>");
  const index = JSON.parse(readFileSync(join(wt, "canvas.json"), "utf8"));
  index.boards.push({ id: "legacy", file: "legacy.html", title: "Legacy", x: 0, y: 0, w: 1, h: 1, status: "ready" });
  writeFileSync(join(wt, "canvas.json"), JSON.stringify(index));
  // The person's own approval of a base board with the same id as the run's board stays as it is.
  recordApproval(w.ctx, project.id, "home-a", "f".repeat(64));
  // A blocking finding is open on the chosen board's content on the run's copy.
  const sha = createHash("sha256").update("<html>a</html>").digest("hex");
  replaceFindings(w.ctx, project.id, view, "home-a", withIds(project.id, view, "home-a", sha, [{ plugin: "fx", rule: "fx.contrast", severity: "block", message: "Text contrast is too low" }]));
  expect(approveRunBoards(w.ctx, project.id, run.id)).toEqual({ approved: [], blocked: ["home-a"] });
  expect(listRunApprovals(w.ctx, project.id, view).size).toBe(0);
  expect(readActivity(w.ctx).entries.map(e => e.text).join("\n")).toMatch(/board home-a is not: blocking findings are open/);
  // Once nothing blocks, only the run's own board is approved; the base approval is untouched.
  replaceFindings(w.ctx, project.id, view, "home-a", []);
  expect(approveRunBoards(w.ctx, project.id, run.id)).toEqual({ approved: ["home-a"], blocked: [] });
  expect([...listRunApprovals(w.ctx, project.id, view)]).toEqual([["home-a", sha]]);
  expect(listApprovals(w.ctx, project.id).get("home-a")).toBe("f".repeat(64));
  expect(w.show(runBranch, "design/home-a.html")).toBe("<html>a</html>");
});

const refusal = async (p: Promise<unknown>) => { try { await p; } catch (e) { return e as { code: string; message: string; hint?: string; data?: { reason?: string } }; } throw new Error("the answer was not refused"); };

test("R1/R2: the review's approve is refused while a board the run drew has a blocking finding in its author's view; the review stays open and revise still works", async () => {
  const { replaceFindings, withIds } = await import("../src/canvas/findings");
  const { w, project, run, a, choose } = await bothParked();
  await choose();
  const sha = createHash("sha256").update("<html>a</html>").digest("hex");
  // The variant's check, filed under its task's view, found a blocking problem in this very content.
  replaceFindings(w.ctx, project.id, `task:${a}`, "home-a", withIds(project.id, `task:${a}`, "home-a", sha, [{ plugin: "fx", rule: "fx.contrast", severity: "block", message: "Text contrast is too low" }]));
  const q = listQuestions(w.ctx, run.id, "open")[0]!;
  const refused = await refusal(answerQuestion(w.ctx, { id: q.id, answer: "approve", expectRev: q.rev }, { spawnRunner: () => 4242, engineDeps: w.deps }));
  expect(refused).toMatchObject({ code: "conflict", data: { reason: "findings_block" } });
  expect(refused.message).toBe("The design cannot be approved yet: board home-a has 1 blocking finding.");
  expect(refused.hint).toContain("answer revise");
  // Nothing was recorded: the review is open and the run waits for it.
  expect(listQuestions(w.ctx, run.id, "open")[0]).toMatchObject({ id: q.id, stepId: "review" });
  expect(getRun(w.ctx, run.id)!.status).toBe("waiting");
  await answerQuestion(w.ctx, { id: q.id, answer: "revise", note: "Fix the contrast", expectRev: q.rev }, { spawnRunner: () => 4242, engineDeps: w.deps });
  expect(stepsOfRun(w.ctx, run.id).some(s => s.stepId === "revise")).toBe(true);
});

test("Q5: the review's approve is refused while a comment the person sent on the run's work waits for the revision; resolved, it goes through", async () => {
  const { addThread, setDelivery, setThreadState } = await import("../src/canvas/comments");
  const { w, project, run, a, choose } = await bothParked();
  await choose();
  // The person commented on the chosen variant's board and sent it: it is queued for the run's revision, which only a revise starts.
  const t = addThread(w.ctx, project.id, { board: "home-a", view: `task:${a}`, file: "home-a.html", boardX: 1, boardY: 1 }, "Make the title larger", "human");
  setDelivery(w.ctx, [t.id], "queued");
  const q = listQuestions(w.ctx, run.id, "open")[0]!;
  const refused = await refusal(answerQuestion(w.ctx, { id: q.id, answer: "approve", expectRev: q.rev }, { spawnRunner: () => 4242, engineDeps: w.deps }));
  expect(refused).toMatchObject({ code: "conflict", data: { reason: "comments_queued" } });
  expect(refused.message).toBe("The design cannot be approved yet: 1 comment you sent waits for the run's revision, which only starts when you answer revise.");
  expect(refused.hint).toMatch(/answer revise/i);
  expect(getRun(w.ctx, run.id)!.status).toBe("waiting");
  // Resolved (the person no longer wants it), nothing waits: the approve goes through.
  setThreadState(w.ctx, t.id, "resolved", "human");
  await answerQuestion(w.ctx, { id: q.id, answer: "approve", expectRev: q.rev }, { spawnRunner: () => 4242, engineDeps: w.deps });
  expect(listQuestions(w.ctx, run.id, "open").some(x => x.id === q.id)).toBe(false);
});

test("R1: with a check plugin on the project, a board not yet checked on the run's copy holds the approve; once checked for its content it goes through", async () => {
  const { installChecker, enableChecker } = await import("./fixtures/canvas-check-plugins");
  const { rememberKind, recordCheck } = await import("../src/canvas/findings");
  const { checkSignature, projectCheckers } = await import("../src/canvas/check");
  const { reportKey } = await import("../src/canvas/report");
  const { listRunApprovals } = await import("../src/canvas/store");
  const { runView } = await import("../src/canvas/views");
  const { shutdownPlugins } = await import("../src/plugins");
  const { w, project, run, choose } = await bothParked();
  try {
    installChecker(w.ctx, "fx-check-a");
    await enableChecker(w.ctx, "fx-check-a");
    rememberKind(w.ctx, project.id, "fx-kind");
    await choose();
    const q = listQuestions(w.ctx, run.id, "open")[0]!;
    const { assertRunApprovable } = await import("../src/canvas/run-link");
    // N6: an answer outside the service never starts a check in its own process; the service's does, for a bounded time.
    const checkModule = await import("../src/canvas/check");
    const { spyOn } = await import("bun:test");
    const spy = spyOn(checkModule, "runChecks");
    try {
      await refusal(assertRunApprovable(w.ctx, project.id, run.id, { waitMs: 200 }));
      expect(spy).not.toHaveBeenCalled();
      await refusal(assertRunApprovable(w.ctx, project.id, run.id, { check: true, waitMs: 200 }));
      expect(spy).toHaveBeenCalled();
    } finally { spy.mockRestore(); }
    // No page renders boards here, so the service cannot check them itself: refused, in words.
    const held = await refusal(assertRunApprovable(w.ctx, project.id, run.id, { check: true, waitMs: 200 }));
    expect(held.message).toBe("The design cannot be approved yet: board home-a is still being checked, try again in a moment.");
    expect(listQuestions(w.ctx, run.id, "open")[0]?.id).toBe(q.id);
    // The check of the run's copy, for its content now, lets it through.
    const view = runView(run.id), sha = createHash("sha256").update("<html>a</html>").digest("hex");
    recordCheck(w.ctx, project.id, view, "home-a", { key: reportKey(w.ctx, project.id, "home-a", view).key, signature: checkSignature(projectCheckers(w.ctx, project.id)), hash: sha });
    const { replaceFindings } = await import("../src/canvas/findings");
    replaceFindings(w.ctx, project.id, view, "home-a", []);
    await answerQuestion(w.ctx, { id: q.id, answer: "approve", expectRev: q.rev }, { spawnRunner: () => 4242, engineDeps: w.deps });
    await w.tick();
    expect(getRun(w.ctx, run.id)!.status).toBe("done");
    expect([...listRunApprovals(w.ctx, project.id, view)]).toEqual([["home-a", sha]]);
  } finally { await shutdownPlugins(w.ctx); }
});

test("Q10: an agent at work on a run's step reads the run's chosen board without naming a view, even when its own copy does not hold it", async () => {
  const { callOp } = await import("../src/api/ops");
  const { linkRunProject } = await import("../src/canvas/store");
  const { w, project, run, choose } = await bothParked();
  await choose();
  // canvas.kind.start links the run to its project: its own worktree is then the run's copy on the canvas.
  linkRunProject(w.ctx, project.id, run.id);
  const q = listQuestions(w.ctx, run.id, "open")[0]!;
  await answerQuestion(w.ctx, { id: q.id, answer: "revise", note: "More air", expectRev: q.rev }, { spawnRunner: () => 4242, engineDeps: w.deps });
  const task = stepsOfRun(w.ctx, run.id).find(s => s.stepId === "revise")!.taskId!;
  // The step's own worktree has the project folder but not the chosen board (its copy is older than the run branch).
  const info = await gitInfo(w.ctx.run, w.repo);
  if ("error" in info) throw new Error(info.error);
  const made = await createTaskWorktree(w.ctx, info, task, w.git(w.repo, "rev-parse", "main"));
  if ("error" in made) throw new Error(made.error);
  mkdirSync(join(made.path, "design"), { recursive: true });
  writeFileSync(join(made.path, "design/canvas.json"), JSON.stringify({ v: 1, name: "Site", boards: [] }));
  updateTask(w.ctx, task, t => { t.state = "running"; t.worktree = made.path; });
  const agent = { ...w.ctx, env: { ...w.ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: task } };
  const got = await callOp(agent, "canvas.board.get", { id: project.id, board: "home-a" }) as { id: string; view: string };
  expect(got).toMatchObject({ id: "home-a", view: `checkout:run-${run.id}` });
  // Another task's view stays out of its reach.
  const other = stepsOfRun(w.ctx, run.id).find(s => s.stepId === "variants" && s.branch === "b")!.taskId!;
  await expect(callOp(agent, "canvas.board.get", { id: project.id, board: "home-b", view: `task:${other}` })).rejects.toMatchObject({ code: "not_found" });
});
