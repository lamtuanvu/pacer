// Publish debt invariants over run-tree shapes (publish-hold.ts). Each case builds a
// tree with the real engine and tick, then checks, after every move:
// I1 no run reads done while its tree owes a publication;
// I2 a superseded child's debt is discharged only by an approved publication in the
//    replacement's tree (the replacement included);
// I3 while any run in a tree has work under way, nothing in it shows publish_hold
//    and no healthy run is failed for a publish debt;
// I4 a tree that owes and has nothing under way is never left waiting with nothing
//    in Needs you.
import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { composeSnapshotRuns } from "../src/api/read-model/runs";
import { createTask, updateTask } from "../src/tasks/store";
import type { DelegateInput } from "../src/tasks/api";
import type { TaskState } from "../src/tasks/types";
import type { Ctx } from "../src/types";
import { deriveWorkflowAttention } from "../src/workflow/attention";
import {
  answerHumanStep, chooseWorkflow, failRun, recordStepResult, retryFailedStep, skipFailedStep, startRun,
  type EngineDeps,
} from "../src/workflow/engine";
import { submitGraph } from "../src/workflow/generate";
import { approvedTipFromReason, unpublishedApproval, unpublishedApprovalInTree } from "../src/workflow/publish-hold";
import { MAX_STEP_RETRIES } from "../src/workflow/retries";
import { failedBranchActions } from "../src/workflow/review";
import type { WorkflowDef } from "../src/workflow/schema";
import {
  addDefinition, getQuestion, getRun, insertQuestion, listDecisions, recordDecision, rootRunId,
  setRunBranch, stepsOfRun, updateRun, workflowDatabase,
  type RunRow,
} from "../src/workflow/store";
import { advanceRuns } from "../src/workflow/tick";
import { chooseStepChildRunId } from "../src/workflow/wakeups";
import { fakeCtx, gitRepo, realRun, tmpDir } from "./helpers";
import { buildRustProbe, closeRustProbe, rustRequest } from "./read-model-rust-helpers";

beforeAll(buildRustProbe, 600_000);
afterAll(closeRustProbe);

const work = (prompt: string) => ({ type: "agent" as const, code: false, prompt });

/** Approved by a person, then published by its ship step. */
const leaf: WorkflowDef = {
  id: "inv/leaf", version: 1, entry: "gate",
  steps: {
    gate: { type: "human", decision: "must", approves: "publish", question: { text: "Ship?", kind: "approve_revise" } },
    ship: work("Ship"),
    done: { type: "end" },
  },
  edges: [{ from: "gate", to: "ship", when: "result.answer == 'approve'" }, { from: "ship", to: "done" }],
};
/** Never asks to publish. */
const helper: WorkflowDef = {
  id: "inv/helper", version: 1, entry: "work",
  steps: { work: work("Help"), done: { type: "end" } },
  edges: [{ from: "work", to: "done" }],
};
const router: WorkflowDef = {
  id: "inv/router", version: 1, entry: "pick",
  steps: { pick: { type: "choose_workflow" }, done: { type: "end" } },
  edges: [{ from: "pick", to: "done" }],
};
/** Two choose steps in parallel. */
const pair: WorkflowDef = {
  id: "inv/pair", version: 1, entry: "go",
  steps: { go: work("Go"), a: { type: "choose_workflow" }, b: { type: "choose_workflow" }, done: { type: "end" } },
  edges: [{ from: "go", to: "a" }, { from: "go", to: "b" }, { from: "a", to: "done" }, { from: "b", to: "done" }],
};
/** Plans its work as a generated graph, with no replan policy. */
const planned: WorkflowDef = {
  id: "inv/planned", version: 1, entry: "plan",
  steps: {
    plan: { type: "generate", prompt: "Plan", limits: { step_types: ["agent"], max_steps: 3 } },
    done: { type: "end" },
  },
  edges: [{ from: "plan", to: "done" }],
};
const plan: WorkflowDef = {
  id: "inv/plan", version: 1, entry: "build",
  steps: { build: { type: "agent", kind: "feature", prompt: "Build" }, done: { type: "end" } },
  edges: [{ from: "build", to: "done" }],
};
/** Consults a chosen child, then publishes itself. */
const consult: WorkflowDef = {
  id: "inv/consult", version: 1, entry: "ask",
  steps: { ask: { type: "choose_workflow" }, ...leaf.steps },
  edges: [{ from: "ask", to: "gate" }, ...leaf.edges],
};

function world() {
  const home = tmpDir();
  const ctx = fakeCtx({ run: realRun, home, pacerHome: join(home, ".pacer"), now: Math.floor(Date.now() / 1000), which: () => null });
  workflowDatabase(ctx);
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders:\n  codex: {}\n");
  const repo = gitRepo();
  const sha = Bun.spawnSync(["git", "-C", repo, "rev-parse", "main"]).stdout.toString().trim();
  for (const def of [leaf, helper, router, pair, consult, planned]) addDefinition(ctx, def, JSON.stringify(def), { prompts: {} });
  const deps: EngineDeps = {
    delegate: async (c: Ctx, input: DelegateInput) => createTask(c, {
      brief: input.brief, kind: input.kind ?? null, requestedExecutor: null, timeoutS: 600,
      ...(input.requestId !== undefined ? { requestId: input.requestId } : {}),
    }),
    stopTask: (c, id) => { updateTask(c, id, t => { t.state = "stopped"; }); },
  };
  const tick = async () => {
    ctx.now += 6;
    await advanceRuns(ctx, () => 4242, deps, { skipDefaultPacing: true, pacingMode: "normal" });
  };
  /** Healthy runs: never failed or stopped for a publish debt. */
  const healthy = new Set<string>();
  const latest = (runId: string, stepId: string) => stepsOfRun(ctx, runId).filter(s => s.stepId === stepId).at(-1)!;

  /** Checks I1, I3 and I4 on every tree in the database. */
  const check = () => {
    const runs = workflowDatabase(ctx).query<{ id: string }, []>("SELECT id FROM workflow_runs").all()
      .map(({ id }) => getRun(ctx, id)!);
    const items = deriveWorkflowAttention(ctx);
    for (const run of runs) {
      // I1
      if (run.status === "done") expect(unpublishedApprovalInTree(ctx, run.id)).toBeNull();
      if (healthy.has(run.id)) expect(["running", "waiting", "done"]).toContain(run.status);
    }
    const isLive = (r: RunRow) => r.status === "running" || r.status === "waiting";
    for (const rootId of new Set(runs.map(r => rootRunId(ctx, r.id)))) {
      const tree = runs.filter(r => rootRunId(ctx, r.id) === rootId);
      const live = tree.filter(isLive);
      if (live.length === 0) continue;
      const underWay = live.some(r => stepsOfRun(ctx, r.id).some(s => {
        if (s.status !== "running" && s.status !== "waiting") return false;
        const child = chooseStepChildRunId(s.result);
        return !child || !isLive(getRun(ctx, child)!);
      }));
      const ids = new Set(tree.map(r => r.id));
      const holds = items.filter(i => i.id.startsWith("publish_hold:") && ids.has(i.run!.id));
      // I3
      if (underWay) expect(holds).toEqual([]);
      // I4
      if (!underWay && unpublishedApprovalInTree(ctx, rootId)) {
        expect(items.some(i => i.run && ids.has(i.run.id))).toBe(true);
      }
    }
  };
  const start = async (def: WorkflowDef) => {
    const run = await startRun(ctx, { workflow: def.id, repo, brief: "b" }, undefined, deps);
    if (def.steps.gate) setRunBranch(ctx, run.id, { branch: "main", base_ref: "main", base_sha: sha });
    return run;
  };
  const choose = async (runId: string, stepId: string, def: WorkflowDef) => {
    const child = await chooseWorkflow(ctx, { runId, stepId, workflow: def.id, reason: "r" }, undefined, deps);
    if (def.steps.gate) setRunBranch(ctx, child.id, { branch: "main", base_ref: "main", base_sha: sha });
    check();
    return child;
  };
  const approve = async (runId: string) => {
    await answerHumanStep(ctx, runId, "gate", "approve", getRun(ctx, runId)!.rev, deps);
    check();
  };
  /** Record the publication the approval asked for (what run.publish records). */
  const publish = (runId: string) => {
    const approval = unpublishedApproval(ctx, runId)!;
    recordDecision(ctx, {
      runId, stepId: approval.stepId, attempt: approval.attempt, actor: "engine", kind: "published",
      choice: "published", reason: `tip=${approvedTipFromReason(approval.reason)}`,
    });
    check();
  };
  /** The step's task ends, then the tick settles it. */
  const settle = async (runId: string, stepId: string, state: TaskState = "done") => {
    const taskId = latest(runId, stepId).taskId!;
    if (state === "done") recordStepResult(ctx, taskId, { summary: "ok" });
    updateTask(ctx, taskId, t => { t.state = state; });
    await tick();
    check();
  };
  const fail = async (runId: string) => {
    healthy.delete(runId);
    await failRun(ctx, runId, "boom", undefined, deps);
    await tick();
    check();
  };
  const retry = async (runId: string, stepId: string) => {
    await retryFailedStep(ctx, { runId, stepId }, undefined, deps);
    check();
  };
  const skip = async (runId: string, stepId: string) => {
    await skipFailedStep(ctx, { runId, stepId }, undefined, deps);
    await tick();
    check();
  };
  /** A chosen leaf approved, its publish not done, then failed: a superseded debt. */
  const owingThenFailed = async (runId: string, stepId: string) => {
    const child = await choose(runId, stepId, leaf);
    await approve(child.id);
    await settle(child.id, "ship");
    expect(getRun(ctx, child.id)!.status).toBe("waiting");
    await fail(child.id);
    expect(unpublishedApproval(ctx, child.id)).not.toBeNull();
    return child;
  };
  const status = (id: string) => getRun(ctx, id)!.status;
  const holds = (id: string) => deriveWorkflowAttention(ctx).filter(i => i.id === `publish_hold:${id}`);
  return {
    ctx, tick, check, healthy, latest, start, choose, approve, publish, settle, fail, retry, skip,
    owingThenFailed, status, holds, deps,
  };
}

type W = ReturnType<typeof world>;

const cases: Array<[string, (w: W) => Promise<void>]> = [
  ["single run, approved and published: done", async w => {
    const run = await w.start(leaf);
    await w.approve(run.id);
    w.publish(run.id);
    await w.settle(run.id, "ship");
    expect(w.status(run.id)).toBe("done");
  }],
  ["single run, approved and its publishing step fails: publish_hold, never done", async w => {
    const run = await w.start(leaf);
    await w.approve(run.id);
    await w.settle(run.id, "ship", "failed");
    expect(w.status(run.id)).toBe("waiting");
    expect(w.holds(run.id)).toHaveLength(1);
  }],
  ["helper child that never publishes: done, no publish_hold", async w => {
    const root = await w.start(router);
    const h = await w.choose(root.id, "pick", helper);
    expect(w.holds(root.id)).toEqual([]);
    await w.settle(h.id, "work");
    expect(w.status(root.id)).toBe("done");
  }],
  ["publishing child still live: the parent waits with nothing failed or held", async w => {
    const root = await w.start(router);
    const y = await w.choose(root.id, "pick", leaf);
    w.healthy.add(root.id).add(y.id);
    await w.approve(y.id);
    for (let i = 0; i < 3; i++) await w.tick();
    w.check();
    expect(w.holds(root.id)).toEqual([]);
    w.publish(y.id);
    await w.settle(y.id, "ship");
    expect(w.status(root.id)).toBe("done");
  }],
  ["replaced: the replacement publishes under approval, so the root is done", async w => {
    const root = await w.start(router);
    await w.owingThenFailed(root.id, "pick");
    expect(w.holds(root.id)).toHaveLength(1);
    await w.retry(root.id, "pick");
    const b = await w.choose(root.id, "pick", leaf);
    await w.approve(b.id);
    w.publish(b.id);
    await w.settle(b.id, "ship");
    expect(w.status(root.id)).toBe("done");
  }],
  ["replaced: a helper replacement fails, so Needs you shows publish_hold (B1)", async w => {
    const root = await w.start(router);
    await w.owingThenFailed(root.id, "pick");
    await w.retry(root.id, "pick");
    const b = await w.choose(root.id, "pick", helper);
    await w.fail(b.id);
    expect(w.status(root.id)).toBe("waiting");
    expect(w.holds(root.id)).toHaveLength(1);
  }],
  ["replaced: a helper replacement ends done, so the root fails with the publish reason (I2)", async w => {
    const root = await w.start(router);
    await w.owingThenFailed(root.id, "pick");
    await w.retry(root.id, "pick");
    const b = await w.choose(root.id, "pick", helper);
    await w.settle(b.id, "work");
    expect(getRun(w.ctx, root.id)).toMatchObject({ status: "failed", reason: "publishing was approved but did not happen" });
  }],
  ["replaced by a router whose helper and publisher run side by side: done (B3 H)", async w => {
    const root = await w.start(router);
    await w.owingThenFailed(root.id, "pick");
    await w.retry(root.id, "pick");
    const r = await w.choose(root.id, "pick", pair);
    await w.settle(r.id, "go");
    const h = await w.choose(r.id, "a", helper);
    const p = await w.choose(r.id, "b", leaf);
    await w.settle(h.id, "work");
    await w.approve(p.id);
    w.publish(p.id);
    await w.settle(p.id, "ship");
    expect(w.status(r.id)).toBe("done");
    expect(w.status(root.id)).toBe("done");
  }],
  ["replaced by a run that consults a helper, then publishes itself: done (B3 H2)", async w => {
    const root = await w.start(router);
    await w.owingThenFailed(root.id, "pick");
    await w.retry(root.id, "pick");
    const c = await w.choose(root.id, "pick", consult);
    const h = await w.choose(c.id, "ask", helper);
    await w.settle(h.id, "work");
    await w.approve(c.id);
    w.publish(c.id);
    await w.settle(c.id, "ship");
    expect(w.status(c.id)).toBe("done");
    expect(w.status(root.id)).toBe("done");
  }],
  ["nested router: superseded debt at the root, the replacement router's helper fails: publish_hold on it", async w => {
    const root = await w.start(router);
    await w.owingThenFailed(root.id, "pick");
    await w.retry(root.id, "pick");
    const r = await w.choose(root.id, "pick", router);
    const h = await w.choose(r.id, "pick", helper);
    await w.fail(h.id);
    expect(w.status(r.id)).toBe("waiting");
    expect(w.holds(r.id)).toHaveLength(1);
    expect(w.status(root.id)).toBe("waiting");
  }],
  ["parallel choose steps: a live publisher is never failed or held for its sibling's failures (B4 J)", async w => {
    const root = await w.start(pair);
    await w.settle(root.id, "go");
    const y = await w.choose(root.id, "a", leaf);
    w.healthy.add(root.id).add(y.id);
    await w.approve(y.id);
    for (let i = 0; i < 4; i++) {
      if (i > 0) await w.retry(root.id, "b");
      const h = await w.choose(root.id, "b", helper);
      await w.fail(h.id);
      expect(w.holds(root.id)).toEqual([]);
    }
    await expect(w.retry(root.id, "b"))
      .rejects.toMatchObject({ code: "not_allowed" });
    await w.tick();
    w.check();
    w.publish(y.id);
    await w.settle(y.id, "ship");
    expect(w.status(y.id)).toBe("done");
    // The end takes the first edge that reaches it; skip the failed step otherwise.
    if (w.status(root.id) !== "done") await w.skip(root.id, "b");
    expect(w.status(root.id)).toBe("done");
  }],
  ["parallel choose steps: a superseded debt while its replacement is still publishing fails nothing (B4)", async w => {
    const root = await w.start(pair);
    await w.settle(root.id, "go");
    await w.owingThenFailed(root.id, "a");
    await w.retry(root.id, "a");
    const y = await w.choose(root.id, "a", leaf);
    w.healthy.add(root.id).add(y.id);
    await w.approve(y.id);
    for (let i = 0; i < 4; i++) {
      if (i > 0) await w.retry(root.id, "b");
      const h = await w.choose(root.id, "b", helper);
      await w.fail(h.id);
      expect(w.holds(root.id)).toEqual([]);
    }
    w.publish(y.id);
    await w.settle(y.id, "ship");
    // The end takes the first edge that reaches it; skip the failed step otherwise.
    if (w.status(root.id) !== "done") await w.skip(root.id, "b");
    expect(w.status(root.id)).toBe("done");
  }],
  ["a generated child with work under way is never held; once it is stuck the debt shows (B5)", async w => {
    const root = await w.start(router);
    await w.owingThenFailed(root.id, "pick");
    await w.retry(root.id, "pick");
    const r = await w.choose(root.id, "pick", planned);
    expect((await submitGraph(w.ctx, { runId: r.id, stepId: "plan", source: plan }, w.deps)).ok).toBe(true);
    await w.tick();
    const generated = workflowDatabase(w.ctx).query<{ id: string }, [string]>(
      "SELECT id FROM workflow_runs WHERE parent_run_id = ?").get(r.id)!.id;
    expect(w.latest(generated, "build").status).toBe("running");
    expect(w.holds(root.id)).toEqual([]);
    expect(w.holds(r.id)).toEqual([]);
    for (let i = 0; i < 2; i++) await w.settle(generated, "build", "failed");
    expect(w.status(root.id)).toBe("waiting");
    const items = deriveWorkflowAttention(w.ctx).filter(item => item.id.startsWith("publish_hold:"));
    expect(items.length).toBeGreaterThan(0);
  }],
  ["retries exhausted on owing children: the root fails with the publish reason", async w => {
    const root = await w.start(router);
    await w.owingThenFailed(root.id, "pick");
    for (let i = 0; i < 3; i++) {
      await w.retry(root.id, "pick");
      const h = await w.choose(root.id, "pick", helper);
      await w.fail(h.id);
    }
    expect(getRun(w.ctx, root.id)).toMatchObject({ status: "failed", reason: "publishing was approved but did not happen" });
  }],
];

/** Find the open failed row an attention action names. */
function failedRowForAction(w: W, action: { params: Record<string, unknown> }) {
  const runId = String(action.params.id);
  const stepId = String(action.params.step);
  const branch = action.params.branch !== undefined ? String(action.params.branch) : undefined;
  return stepsOfRun(w.ctx, runId).filter(s =>
    s.stepId === stepId
    && (branch === undefined ? s.branch === undefined : s.branch === branch)
    && s.status === "failed",
  ).sort((a, b) => b.attempt - a.attempt)[0];
}

/** At a checkpoint: every offered retry/skip must be allowed by the shared rule (and
 *  therefore by the engine). Empty step_failed items are forbidden. */
function assertOfferedFailedStepActionsAccepted(w: W): void {
  const items = deriveWorkflowAttention(w.ctx);
  for (const item of items) {
    if (item.id.startsWith("step_failed:")) {
      expect(item.actions.some(a => a.op === "step.skip" || a.op === "step.retry")).toBe(true);
    }
    for (const action of item.actions) {
      if (action.op !== "step.skip" && action.op !== "step.retry") continue;
      const row = failedRowForAction(w, action);
      expect(row, `${item.id} offers ${action.op} for a missing row`).toBeTruthy();
      const allowed = failedBranchActions(w.ctx, stepsOfRun(w.ctx, row!.runId), row!);
      if (action.op === "step.skip") {
        expect(allowed.skip, `${item.id} offers skip that the rule refuses`).toBe(true);
      } else {
        expect(allowed.retry, `${item.id} offers retry that the rule refuses`).toBe(true);
      }
    }
  }
}

for (const [name, run] of cases) {
  test(`publish invariants: ${name}`, async () => {
    const w = world();
    await run(w);
    w.check();
    // I1, directly on the decisions: a done run whose tree saw an approval has a publication.
    for (const { id } of workflowDatabase(w.ctx).query<{ id: string }, []>("SELECT id FROM workflow_runs WHERE status = 'done'").all()) {
      const approvals = listDecisions(w.ctx, id).filter(d => d.kind === "publish_approved" && d.actor === "person");
      if (approvals.length > 0) expect(listDecisions(w.ctx, id).some(d => d.kind === "published")).toBe(true);
    }
  });
}

test("publish invariants: every offered failed-step action across the table is accepted when pressed", async () => {
  // Hook every checkpoint of the invariant table: offered retry/skip must match the shared rule.
  for (const [, run] of cases) {
    const w = world();
    const baseCheck = w.check;
    w.check = () => {
      baseCheck();
      assertOfferedFailedStepActionsAccepted(w);
    };
    await run(w);
    w.check();
  }
}, 60_000);

test("publish invariants: pressing offered actions on owing choose / parallel cap never refuses", async () => {
  // Router whose chosen child still owes: Skip must not be offered; Retry must press cleanly.
  {
    const w = world();
    const root = await w.start(router);
    await w.owingThenFailed(root.id, "pick");
    const rows = stepsOfRun(w.ctx, root.id);
    const pick = rows.filter(s => s.stepId === "pick" && s.status === "failed").at(-1)!;
    expect(failedBranchActions(w.ctx, rows, pick)).toEqual({ retry: true, skip: false });
    // Planner leaves the failure: Needs you then offers Retry only.
    workflowDatabase(w.ctx).query(
      "UPDATE workflow_wakeups SET done_at = ? WHERE run_id = ? AND cause = 'step_failed' AND done_at IS NULL",
    ).run(w.ctx.now, root.id);
    const live = getRun(w.ctx, root.id)!;
    updateRun(w.ctx, live.id, live.rev, { orchestratorState: "idle" });
    assertOfferedFailedStepActionsAccepted(w);
    const actions = deriveWorkflowAttention(w.ctx)
      .filter(i => i.id.startsWith("step_failed:"))
      .flatMap(i => i.actions.filter(a => a.op === "step.skip" || a.op === "step.retry"));
    expect(actions.map(a => a.op)).toEqual(["step.retry"]);
    const row = failedRowForAction(w, actions[0]!)!;
    await expect(retryFailedStep(w.ctx, { runId: row.runId, stepId: row.stepId }, undefined, w.deps))
      .resolves.toBeTruthy();
  }
  // Parallel choose at the retry cap while a sibling still publishes: no refused Skip.
  {
    const w = world();
    const root = await w.start(pair);
    await w.settle(root.id, "go");
    const y = await w.choose(root.id, "a", leaf);
    w.healthy.add(root.id).add(y.id);
    await w.approve(y.id);
    await w.owingThenFailed(root.id, "b");
    for (let i = 0; i < 3; i++) {
      await w.retry(root.id, "b");
      await w.owingThenFailed(root.id, "b");
    }
    assertOfferedFailedStepActionsAccepted(w);
    const items = deriveWorkflowAttention(w.ctx).filter(i => i.id.startsWith(`step_failed:${root.id}:b`));
    expect(items).toEqual([]);
    const wakes = workflowDatabase(w.ctx).query<{ cause: string }, [string]>(
      "SELECT cause FROM workflow_wakeups WHERE run_id = ? AND done_at IS NULL AND cause = 'step_failed'",
    ).all(root.id);
    expect(wakes).toEqual([]);
    expect(w.holds(root.id)).toEqual([]);
  }
}, 60_000);

test("publish invariants: open planner ask on a failed parallel choose counts as work (M1)", async () => {
  // Parallel choose: sibling `a` stays publishing while `b` reaches the publish
  // dead-end shape. Raise the planner's blocking ask, then fail `a`'s child so the
  // tree would be idle — only that ask must count as work, keep the dead end from
  // firing, leave the question open, and still offer an accepted action.
  const w = world();
  const root = await w.start(pair);
  await w.settle(root.id, "go");
  const y = await w.choose(root.id, "a", leaf);
  w.healthy.add(root.id).add(y.id);
  await w.approve(y.id);
  await w.owingThenFailed(root.id, "b");
  for (let i = 0; i < MAX_STEP_RETRIES; i++) {
    await w.retry(root.id, "b");
    await w.owingThenFailed(root.id, "b");
  }
  expect(w.status(root.id)).not.toBe("failed");
  const failed = stepsOfRun(w.ctx, root.id)
    .filter(s => s.stepId === "b" && s.status === "failed")
    .sort((a, b) => b.attempt - a.attempt)[0]!;
  const q = insertQuestion(w.ctx, {
    runId: root.id,
    stepId: failed.stepId,
    attempt: failed.attempt,
    askerKind: "orchestrator",
    text: "Retry publishing, or stop?",
    answerType: "single",
    options: [{ value: "retry" }, { value: "stop" }],
    blocks: "step",
    answerer: "person",
  });
  await failRun(w.ctx, y.id, "boom", undefined, w.deps);
  workflowDatabase(w.ctx).query(
    "UPDATE workflow_wakeups SET done_at = ? WHERE run_id = ? AND done_at IS NULL",
  ).run(w.ctx.now, root.id);
  const live = getRun(w.ctx, root.id)!;
  updateRun(w.ctx, live.id, live.rev, { orchestratorState: "idle" });
  await w.tick();
  expect(w.status(root.id)).not.toBe("failed");
  expect(getQuestion(w.ctx, q.id)?.status).toBe("open");
  expect(w.holds(root.id)).toEqual([]);
  const items = deriveWorkflowAttention(w.ctx);
  const questionItem = items.find(i => i.id === `question:${q.id}`);
  expect(questionItem).toBeTruthy();
  expect(questionItem!.actions.some(a => a.op === "question.answer")).toBe(true);
  assertOfferedFailedStepActionsAccepted(w);
}, 60_000);

test("publish invariants: nested router at the retry cap with discharged debt — TS/Rust waits_on you (M2)", async () => {
  // Nested router: a superseded owing child is discharged by a published-then-failed
  // replacement, then helpers burn the retry cap. Skip is allowed (debt gone), so
  // waits_on is "you". Rust must match TS (not treat the superseded debt as live).
  const w = world();
  const root = await w.start(router);
  const nested = await w.choose(root.id, "pick", router);
  w.healthy.add(root.id);
  await w.owingThenFailed(nested.id, "pick");
  await w.retry(nested.id, "pick");
  const published = await w.choose(nested.id, "pick", leaf);
  await w.approve(published.id);
  w.publish(published.id);
  await w.fail(published.id);
  expect(unpublishedApproval(w.ctx, published.id)).toBeNull();
  expect(unpublishedApprovalInTree(w.ctx, nested.id)).toBeNull();
  for (let i = 0; i < MAX_STEP_RETRIES - 1; i++) {
    await w.retry(nested.id, "pick");
    const h = await w.choose(nested.id, "pick", helper);
    await w.fail(h.id);
  }
  // Cap spent; skip is open because the superseded debt was discharged.
  const rows = stepsOfRun(w.ctx, nested.id);
  const pick = rows.filter(s => s.stepId === "pick" && s.status === "failed").at(-1)!;
  expect(failedBranchActions(w.ctx, rows, pick)).toEqual({ retry: false, skip: true });
  workflowDatabase(w.ctx).query(
    "UPDATE workflow_wakeups SET done_at = ? WHERE run_id = ? AND done_at IS NULL",
  ).run(w.ctx.now, nested.id);
  const live = getRun(w.ctx, nested.id)!;
  updateRun(w.ctx, live.id, live.rev, { orchestratorState: "idle" });
  const ts = composeSnapshotRuns(w.ctx).find(r => r.id === nested.id)!;
  expect(ts.waits_on).toBe("you");
  const rust = (await rustRequest(w.ctx, { op: "runs" }) as Array<{ id: string; waits_on: string }>)
    .find(r => r.id === nested.id)!;
  expect(rust.waits_on).toBe("you");
  expect(rust.waits_on).toBe(ts.waits_on);
}, 120_000);

test("publish invariants: retry at the cap on an owing choose names the retry limit (M3)", async () => {
  // Keep a sibling publishing so the dead end does not fire; the owing choose at
  // the cap must name the retry limit (not "not actionable").
  const w = world();
  const root = await w.start(pair);
  await w.settle(root.id, "go");
  const y = await w.choose(root.id, "a", leaf);
  w.healthy.add(root.id).add(y.id);
  await w.approve(y.id);
  await w.owingThenFailed(root.id, "b");
  for (let i = 0; i < MAX_STEP_RETRIES; i++) {
    await w.retry(root.id, "b");
    await w.owingThenFailed(root.id, "b");
  }
  expect(w.status(root.id)).not.toBe("failed");
  const rows = stepsOfRun(w.ctx, root.id);
  const pick = rows.filter(s => s.stepId === "b" && s.status === "failed").at(-1)!;
  expect(failedBranchActions(w.ctx, rows, pick)).toEqual({ retry: false, skip: false });
  await expect(retryFailedStep(w.ctx, { runId: root.id, stepId: "b" }, undefined, w.deps))
    .rejects.toThrow(new RegExp(`b.*retry limit \\(${MAX_STEP_RETRIES}\\)|retry limit \\(${MAX_STEP_RETRIES}\\).*b`));
}, 60_000);
