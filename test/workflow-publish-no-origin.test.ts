// A repository with no `origin` remote cannot be published. The publish operation says so plainly, and a run whose publication
// failed for that reason fails with that message instead of asking the person to approve publishing again and again.
import { expect, test } from "bun:test";
import { join } from "node:path";
import { fakeCtx, gitRepo, realRun } from "./helpers";
import { createTask, updateTask } from "../src/tasks/store";
import { ensureRunBranch, integrationWorktree } from "../src/workflow/branch";
import { onTaskSettled, recordStepResult, startRun, type EngineDeps } from "../src/workflow/engine";
import { parseWorkflow } from "../src/workflow/parse";
import { NO_ORIGIN, publishRun } from "../src/workflow/publish";
import { answerQuestion } from "../src/workflow/questions";
import { addDefinition, getRun, insertRun, listQuestions, recordDecision, stepsOfRun, workflowDatabase } from "../src/workflow/store";

test("publishing a run whose repository has no origin remote is refused with a clear message", async () => {
  const ctx = fakeCtx({ run: realRun });
  workflowDatabase(ctx);
  const repo = gitRepo();
  const run = insertRun(ctx, { workflow: "t/feat", version: 1, repo, brief: "b", stepMode: "plain" });
  await ensureRunBranch(ctx, run);
  const wt = await integrationWorktree(ctx, getRun(ctx, run.id)!);
  await Bun.write(join(wt, "feat.txt"), "feat");
  await ctx.run(["git", "-C", wt, "add", "."], 10_000);
  await ctx.run(["git", "-C", wt, "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "feat"], 10_000);
  const live = getRun(ctx, run.id)!;
  const tip = (await ctx.run(["git", "-C", repo, "rev-parse", live.branch!], 10_000)).stdout.trim().toLowerCase();
  recordDecision(ctx, { runId: run.id, stepId: "ask", attempt: 1, actor: "person", kind: "publish_approved", choice: "approve", reason: `approves: publish tip=${tip}` });
  ctx.which = (name: string) => (name === "gh" ? "/usr/bin/false" : "/usr/bin/fake");
  await expect(publishRun(ctx, run.id, { draft: false, title: "t", body: "b", expectRev: live.rev }))
    .rejects.toMatchObject({ code: "not_allowed", message: NO_ORIGIN });
});

const SOURCE = `id: t/publish-loop
version: 1
steps:
  approve_publish:
    type: human
    decision: must
    approves: publish
    question: { text: "Approve publishing?", kind: approve_revise }
  open_pr: { type: agent, kind: research, code: false, prompt: "publish", result: { required: [published] } }
  done: { type: end }
edges:
  - [approve_publish, open_pr, "result.answer == 'approve'"]
  - [open_pr, done, "result.published == true"]
  - [open_pr, approve_publish, "not (result.published == true)", { max_loops: 3 }]
`;

async function publishFails(withOrigin: boolean) {
  const ctx = fakeCtx({ run: realRun, now: Math.floor(Date.now() / 1000) });
  workflowDatabase(ctx);
  const repo = gitRepo();
  if (withOrigin) expect((await ctx.run(["git", "-C", repo, "remote", "add", "origin", join(repo, "nowhere.git")], 5_000)).code).toBe(0);
  const { def, errors } = parseWorkflow(SOURCE);
  expect(errors).toEqual([]);
  addDefinition(ctx, def!, SOURCE);
  const deps: EngineDeps = {
    delegate: async (c, input) => createTask(c, { brief: input.brief, kind: input.kind ?? null, requestedExecutor: null, timeoutS: 600, ...(input.requestId !== undefined ? { requestId: input.requestId } : {}) }),
    stopTask: (c, id) => { updateTask(c, id, t => { t.state = "stopped"; }); },
  };
  const run = await startRun(ctx, { workflow: "t/publish-loop", repo, brief: "b" }, undefined, deps);
  await ensureRunBranch(ctx, getRun(ctx, run.id)!);
  const q = listQuestions(ctx, run.id, "open")[0]!;
  await answerQuestion(ctx, { id: q.id, answer: "approve", expectRev: q.rev }, { spawnRunner: () => 4242, engineDeps: deps });
  const task = stepsOfRun(ctx, run.id).find(s => s.stepId === "open_pr")!.taskId!;
  recordStepResult(ctx, task, { published: false, error: "'origin' does not appear to be a git repository" });
  updateTask(ctx, task, t => { t.state = "done"; });
  await onTaskSettled(ctx, task, undefined, deps);
  return { ctx, run };
}

test("a failed publication in a repository with no origin fails the run with that reason, instead of asking to approve again", async () => {
  const { ctx, run } = await publishFails(false);
  const after = getRun(ctx, run.id)!;
  expect(after.status).toBe("failed");
  expect(after.reason ?? "").toContain(NO_ORIGIN);
  expect(listQuestions(ctx, run.id, "open")).toEqual([]);
});

test("with an origin remote, a failed publication still returns to the publish approval", async () => {
  const { ctx, run } = await publishFails(true);
  expect(getRun(ctx, run.id)!.status).toBe("waiting");
  expect(listQuestions(ctx, run.id, "open")[0]?.stepId).toBe("approve_publish");
});
