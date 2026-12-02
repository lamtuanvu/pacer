// Cross-run reads for a resolved run participant (ADR 0011 amendment).
// Rust has no caller-policy crate for these ops: the front door forwards prg_
// and work-grant posts to this core (crates/server/src/serve/auth.rs).
import { expect, test, describe } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, tmpDir } from "./helpers";
import { CoreError } from "../src/core/errors";
import { assertCallerCanInvoke } from "../src/api/caller-policy";
import { callOp } from "../src/api/ops";
import { runCmd } from "../src/commands/run";
import { stepCmd } from "../src/commands/run";
import { main } from "../src/cli";
import { createTask, updateTask } from "../src/tasks/store";
import { issueWorkGrant, registerWork } from "../src/dispatch/work";
import { issueRunGrant } from "../src/workflow/run-grant";
import { insertTurn } from "../src/workflow/wakeups";
import {
  insertRun, insertStep, recordDecision, type RunRow,
} from "../src/workflow/store";
import type { Ctx } from "../src/types";

const READS = ["run.get", "run.list", "workflow.list", "workflow.validate"] as const;
const WRITES = ["run.decide", "step.skip", "step.retry", "step.result"] as const;
const OPS = [...READS, ...WRITES] as const;
type Op = (typeof OPS)[number];
type Scope = "own" | "other";
type Caller =
  | "person"
  | "ordinary-executor"
  | "ordinary-task"
  | "step"
  | "orchestrator"
  | "step-narrowed";

const CALLERS: Caller[] = [
  "person", "ordinary-executor", "ordinary-task", "step", "orchestrator", "step-narrowed",
];

/** Allow when the caller may perform the op on that run. run.list "other" means the other run is visible. */
function expectVerdict(caller: Caller, op: Op, scope: Scope): "allow" | "deny" {
  if (caller === "person") {
    if (op === "run.decide" || op === "step.result") return "deny";
    return "allow";
  }
  if (caller === "ordinary-executor" || caller === "ordinary-task") return "deny";
  if (op === "step.result") return caller === "step" || caller === "step-narrowed" ? "allow" : "deny";
  if (op === "run.decide" || op === "step.skip" || op === "step.retry") {
    return caller === "orchestrator" && scope === "own" ? "allow" : "deny";
  }
  // Reads.
  if (caller === "step-narrowed" && (op === "run.get" || op === "run.list") && scope === "other") return "deny";
  return "allow";
}

function writeStrategy(ctx: Ctx, extra = "") {
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(
    join(ctx.pacerHome, "strategy.yaml"),
    `planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n${extra}`,
  );
}

interface World {
  ctx: Ctx;
  own: RunRow;
  other: RunRow;
  stepTaskId: string;
  plainTaskId: string;
  grant: string;
  secret: string;
}

function world(narrow: boolean): World {
  const ctx = fakeCtx();
  writeStrategy(ctx, narrow
    ? "messaging:\n  rules:\n    - {effect: deny, relation: [run_peer]}\n"
    : "");
  const repo = tmpDir();
  const own = insertRun(ctx, { workflow: "t/a", version: 1, repo, brief: "run A", title: "A" });
  const other = insertRun(ctx, { workflow: "t/b", version: 1, repo, brief: "run B", title: "B" });
  const stepTask = createTask(ctx, {
    brief: { goal: "step", repo }, kind: "research", requestedExecutor: null, timeoutS: 600,
  });
  const plain = createTask(ctx, {
    brief: { goal: "plain", repo }, kind: "research", requestedExecutor: null, timeoutS: 600,
  });
  const orch = createTask(ctx, {
    brief: { goal: "orch", repo }, kind: "orchestrate", requestedExecutor: null, timeoutS: 600,
  });
  updateTask(ctx, orch.id, t => { t.state = "running"; });
  insertStep(ctx, {
    runId: own.id, stepId: "work", attempt: 1, branch: "", taskId: stepTask.id, status: "running",
  });
  insertTurn(ctx, {
    id: narrow ? "turn_narrow" : "turn_open", runId: own.id, planner: "claude-code", status: "running",
    startedAt: ctx.now, deadline: ctx.now + 1200, taskId: orch.id,
  });
  const grant = issueRunGrant(ctx, { runId: own.id, turnId: narrow ? "turn_narrow" : "turn_open", deadline: ctx.now + 3600 });
  const secret = narrow ? "secret-narrow" : "secret-open";
  recordDecision(ctx, {
    runId: other.id, stepId: "work", attempt: 1, actor: "person", kind: "note", choice: "keep", reason: secret,
  });
  recordDecision(ctx, {
    runId: own.id, stepId: "work", attempt: 1, actor: "person", kind: "note", choice: "keep", reason: secret,
  });
  return { ctx, own, other, stepTaskId: stepTask.id, plainTaskId: plain.id, grant, secret };
}

function callerCtx(w: World, caller: Caller): Ctx {
  const env = { ...w.ctx.env, PACER_API: "inprocess" };
  if (caller === "person") return { ...w.ctx, env };
  if (caller === "ordinary-executor") return { ...w.ctx, env: { ...env, PACER_ROLE: "executor" } };
  if (caller === "ordinary-task") {
    return { ...w.ctx, env: { ...env, PACER_ROLE: "executor", PACER_TASK_ID: w.plainTaskId } };
  }
  if (caller === "step" || caller === "step-narrowed") {
    return { ...w.ctx, env: { ...env, PACER_ROLE: "executor", PACER_TASK_ID: w.stepTaskId } };
  }
  return {
    ...w.ctx,
    env: { ...env, PACER_ROLE: "orchestrator", PACER_RUN_GRANT: w.grant, PACER_TASK_ID: undefined },
  };
}

function params(w: World, op: Op, scope: Scope): Record<string, unknown> {
  const id = scope === "own" ? w.own.id : w.other.id;
  if (op === "run.get") return { id };
  if (op === "run.list") return {};
  if (op === "workflow.list") return {};
  if (op === "workflow.validate") return { source: "id: t\nversion: 1\n" };
  if (op === "run.decide") return { id, step: "work", choice: "yes", reason: "because" };
  if (op === "step.skip" || op === "step.retry") return { id, step: "work", expect_rev: 1 };
  return { result: { ok: true } };
}

function codeOf(error: unknown): string {
  if (error instanceof CoreError) return error.code;
  if (error && typeof error === "object" && "code" in error && typeof error.code === "string") return error.code;
  return "";
}

async function verdict(ctx: Ctx, op: Op, params: Record<string, unknown>, w: World, scope: Scope): Promise<"allow" | "deny"> {
  try {
    assertCallerCanInvoke(ctx, op, params);
  } catch (error) {
    if (codeOf(error) === "not_allowed") return "deny";
    throw error;
  }
  try {
    const result = await callOp(ctx, op, params) as { run?: { id: string }; decisions?: unknown } | { id: string }[];
    if (op === "run.list") {
      const ids = (result as { id: string }[]).map(row => row.id);
      const want = scope === "own" ? w.own.id : w.other.id;
      return ids.includes(want) ? "allow" : "deny";
    }
    if (op === "run.get") {
      const got = result as { run: { id: string }; decisions?: { reason: string }[] };
      if (got.run.id !== (scope === "own" ? w.own.id : w.other.id)) return "deny";
      const person = !ctx.env.PACER_ROLE && !ctx.env.PACER_RUN_GRANT;
      if (person) {
        if (!got.decisions?.some(d => d.reason === w.secret)) return "deny";
      } else if (got.decisions !== undefined) {
        return "deny";
      }
    }
    return "allow";
  } catch (error) {
    const code = codeOf(error);
    if (code === "not_allowed" || code === "not_found") return "deny";
    return "allow";
  }
}

describe("caller × op × run", () => {
  const open = world(false);
  const narrowed = world(true);
  const cases = CALLERS.flatMap(caller =>
    OPS.flatMap(op => (["own", "other"] as const).map(scope => ({ caller, op, scope }))));

  for (const row of cases) {
    test(`${row.caller} ${row.op} ${row.scope} → ${expectVerdict(row.caller, row.op, row.scope)}`, async () => {
      const w = row.caller === "step-narrowed" ? narrowed : open;
      const ctx = callerCtx(w, row.caller);
      expect(await verdict(ctx, row.op, params(w, row.op, row.scope), w, row.scope))
        .toBe(expectVerdict(row.caller, row.op, row.scope));
    });
  }
});

test("run show --json is run.get and omits the other run's decision log", async () => {
  const w = world(false);
  const ctx = callerCtx(w, "step");
  const shown = await runCmd(["show", w.other.id, "--json"], ctx, {});
  expect(shown.code).toBe(0);
  expect(shown.out).toContain(w.other.id);
  expect(shown.out).not.toContain(w.secret);
});

test("a service work grant for a step task reads another run and cannot change it", async () => {
  const w = world(false);
  updateTask(w.ctx, w.stepTaskId, t => { t.state = "running"; });
  registerWork(w.ctx, w.stepTaskId, { allowDelegation: true });
  const grant = issueWorkGrant(w.ctx, w.stepTaskId, 1);
  // Same shape as the service bearer: role set, client task id dropped.
  const ctx = {
    ...w.ctx,
    env: {
      ...w.ctx.env,
      PACER_API: "inprocess",
      PACER_ROLE: "executor",
      PACER_WORK_GRANT: grant,
      PACER_TASK_ID: undefined,
    },
  };
  const got = await callOp(ctx, "run.get", { id: w.other.id }) as { run: { id: string }; decisions?: unknown };
  expect(got.run.id).toBe(w.other.id);
  expect(got.decisions).toBeUndefined();
  await expect(callOp(ctx, "step.skip", { id: w.other.id, step: "work", expect_rev: 1 }))
    .rejects.toThrow(/not allowed by this work grant/);
});

test("a service work grant for an ordinary task cannot read a run", async () => {
  const w = world(false);
  updateTask(w.ctx, w.plainTaskId, t => { t.state = "running"; });
  registerWork(w.ctx, w.plainTaskId, { allowDelegation: true });
  const grant = issueWorkGrant(w.ctx, w.plainTaskId, 1);
  const ctx = {
    ...w.ctx,
    env: {
      ...w.ctx.env,
      PACER_API: "inprocess",
      PACER_ROLE: "executor",
      PACER_WORK_GRANT: grant,
      PACER_TASK_ID: undefined,
    },
  };
  await expect(callOp(ctx, "run.get", { id: w.other.id }))
    .rejects.toThrow(/not allowed by this work grant/);
});

test("the work-grant CLI lets a step show another run and still refuses a skip", async () => {
  const w = world(false);
  updateTask(w.ctx, w.stepTaskId, t => { t.state = "running"; });
  registerWork(w.ctx, w.stepTaskId, { allowDelegation: true });
  const grant = issueWorkGrant(w.ctx, w.stepTaskId, 1);
  const ctx = {
    ...w.ctx,
    env: {
      ...w.ctx.env,
      PACER_API: "inprocess",
      PACER_ROLE: "executor",
      PACER_TASK_ID: w.stepTaskId,
      PACER_WORK_GRANT: grant,
    },
  };
  const shown = await main(["run", "show", w.other.id, "--json"], ctx);
  expect(shown.code).toBe(0);
  expect(shown.out).toContain(w.other.id);
  expect(shown.out).not.toContain(w.secret);
  const skipped = await main(["step", "skip", w.other.id, "work"], ctx);
  expect(skipped.code).toBe(2);
  expect(skipped.err).toContain("work grants only allow scoped dispatch commands");
  updateTask(w.ctx, w.plainTaskId, t => { t.state = "running"; });
  registerWork(w.ctx, w.plainTaskId, { allowDelegation: true });
  const plain = {
    ...ctx,
    env: { ...ctx.env, PACER_TASK_ID: w.plainTaskId, PACER_WORK_GRANT: issueWorkGrant(w.ctx, w.plainTaskId, 1) },
  };
  const refused = await main(["run", "show", w.other.id, "--json"], plain);
  expect(refused.code).toBe(2);
  expect(refused.err).toContain("work grants only allow scoped dispatch commands");
});

test("an orchestrator CLI shows another run and cannot skip it", async () => {
  const w = world(false);
  const ctx = callerCtx(w, "orchestrator");
  const shown = await main(["run", "show", w.other.id, "--json"], ctx);
  expect(shown.code).toBe(0);
  expect(shown.out).toContain(w.other.id);
  expect(shown.out).not.toContain(w.secret);
  const skipped = await main(["step", "skip", w.other.id, "work"], ctx);
  expect(skipped.code).toBe(2);
  expect(skipped.err).toMatch(/outside this run grant/);
});

test("a step task cannot skip another run", async () => {
  const w = world(false);
  const ctx = callerCtx(w, "step");
  const skipped = await stepCmd(["skip", w.other.id, "work"], ctx, {});
  expect(skipped.code).not.toBe(0);
  expect(`${skipped.err}\n${skipped.out}`).toContain("PACER_ROLE=executor");
});

test("task.review verdict retry stays refused for a run grant", async () => {
  const w = world(false);
  const ctx = callerCtx(w, "orchestrator");
  await expect(callOp(ctx, "task.review", { id: w.stepTaskId, verdict: "retry", executor: "codex" }))
    .rejects.toThrow(/never delegate via retry/);
});

test("a tree rule denying run_peer hides the other run from a step task", async () => {
  const ctx = fakeCtx();
  writeStrategy(ctx);
  const repo = tmpDir();
  const top = createTask(ctx, { brief: { goal: "top", repo }, kind: "feature", requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, top.id, t => { t.state = "running"; t.origin = "external:claude-code"; });
  registerWork(ctx, top.id, { allowDelegation: true });
  updateTask(ctx, top.id, t => {
    t.messaging = { rules: [{ effect: "deny", relation: ["run_peer"] }] };
  });
  const own = insertRun(ctx, { workflow: "t/a", version: 1, repo, brief: "a" });
  const other = insertRun(ctx, { workflow: "t/b", version: 1, repo, brief: "b" });
  const step = createTask(ctx, { brief: { goal: "step", repo }, kind: "research", requestedExecutor: null, timeoutS: 600 });
  registerWork(ctx, step.id, {}, top.id);
  insertStep(ctx, { runId: own.id, stepId: "work", attempt: 1, branch: "", taskId: step.id, status: "running" });
  const exec = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: step.id } };
  const ownGot = await callOp(exec, "run.get", { id: own.id }) as { run: { id: string } };
  expect(ownGot.run.id).toBe(own.id);
  await expect(callOp(exec, "run.get", { id: other.id })).rejects.toThrow(`unknown run ${other.id}`);
  const listed = await callOp(exec, "run.list", {}) as { id: string }[];
  expect(listed.map(row => row.id)).toContain(own.id);
  expect(listed.map(row => row.id)).not.toContain(other.id);
});

test("a project rule denying run_peer hides the other run", async () => {
  const ctx = fakeCtx();
  writeStrategy(ctx);
  const repo = tmpDir();
  const key = "github.com/example/reads";
  const stamp = (id: string) => updateTask(ctx, id, t => {
    t.repo = { key, label: "reads", path: repo, source: "local" } as typeof t.repo;
  });
  const top = createTask(ctx, { brief: { goal: "top", repo }, kind: "feature", requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, top.id, t => { t.state = "running"; t.origin = "external:claude-code"; });
  stamp(top.id);
  registerWork(ctx, top.id, { allowDelegation: true });
  const own = insertRun(ctx, { workflow: "t/a", version: 1, repo, brief: "a" });
  const other = insertRun(ctx, { workflow: "t/b", version: 1, repo, brief: "b" });
  const step = createTask(ctx, { brief: { goal: "step", repo }, kind: "research", requestedExecutor: null, timeoutS: 600 });
  stamp(step.id);
  registerWork(ctx, step.id, {}, top.id);
  insertStep(ctx, { runId: own.id, stepId: "work", attempt: 1, branch: "", taskId: step.id, status: "running" });
  await callOp(ctx, "project.messaging.set", {
    repo: key, expect_rev: 0,
    rules: [{ effect: "deny", relation: ["run_peer"] }],
  });
  const exec = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: step.id } };
  await expect(callOp(exec, "run.get", { id: other.id })).rejects.toThrow(`unknown run ${other.id}`);
  const listed = await callOp(exec, "run.list", {}) as { id: string }[];
  expect(listed.map(row => row.id)).not.toContain(other.id);
});
