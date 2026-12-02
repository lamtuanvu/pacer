// Cross-run reads for a resolved run participant (ADR 0011 amendment).
// Rust has no caller-policy crate for these ops: the front door forwards prg_
// and work-grant posts to this core (crates/server/src/serve/auth.rs).
import { expect, spyOn, test, describe } from "bun:test";
import * as fs from "node:fs";
import * as cp from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve, sep } from "node:path";
import { fakeCtx, gitRepo, realRun, tmpDir } from "./helpers";
import { resolveRepo } from "../src/core/repos";
import { CoreError } from "../src/core/errors";
import { assertCallerCanInvoke } from "../src/api/caller-policy";
import { callOp } from "../src/api/ops";
import { runCmd } from "../src/commands/run";
import { stepCmd } from "../src/commands/run";
import { main } from "../src/cli";
import { startServer } from "../src/serve/http";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { issueWorkGrant, registerWork, revokeWorkGrants } from "../src/dispatch/work";
import { issueRunGrant, revokeRunGrant } from "../src/workflow/run-grant";
import { insertTurn } from "../src/workflow/wakeups";
import { parseWorkflow } from "../src/workflow/parse";
import { startRun, type EngineDeps } from "../src/workflow/engine";
import {
  addDefinition, getRun, insertRun, insertStep, recordDecision, stepsOfRun, type RunRow,
} from "../src/workflow/store";
import type { TaskRecord } from "../src/tasks/types";
import type { Ctx } from "../src/types";

const VALID = "id: t/ok\nversion: 1\nsteps:\n  work: { type: agent, kind: research, prompt: W }\n  done: { type: end }\nedges:\n  - [work, done]\n";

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

function installWorkflow(ctx: Ctx, id: string) {
  const source = `id: ${id}\nversion: 1\nsteps:\n  work: { type: agent, kind: research, prompt: W }\n  done: { type: end }\nedges:\n  - [work, done]\n`;
  const parsed = parseWorkflow(source);
  if (!parsed.def || parsed.errors.length > 0) {
    throw new Error(parsed.errors.map(error => `${error.path}: ${error.message}`).join("; "));
  }
  addDefinition(ctx, parsed.def, source);
}

function world(narrow: boolean, stepStatus: "running" | "failed" = "running"): World {
  const ctx = fakeCtx();
  writeStrategy(ctx, narrow
    ? "messaging:\n  rules:\n    - {effect: deny, relation: [run_peer]}\n"
    : "");
  installWorkflow(ctx, "t/a");
  installWorkflow(ctx, "t/b");
  const repo = tmpDir();
  const own = insertRun(ctx, { workflow: "t/a", version: 1, repo, brief: "run A", title: "A", stepMode: "plain" });
  const other = insertRun(ctx, { workflow: "t/b", version: 1, repo, brief: "run B", title: "B", stepMode: "plain" });
  const stepTask = createTask(ctx, {
    brief: { goal: "step", repo }, kind: "research", requestedExecutor: null, timeoutS: 600,
  });
  const plain = createTask(ctx, {
    brief: { goal: "plain", repo }, kind: "research", requestedExecutor: null, timeoutS: 600,
  });
  const otherStep = createTask(ctx, {
    brief: { goal: "other step", repo }, kind: "research", requestedExecutor: null, timeoutS: 600,
  });
  const orch = createTask(ctx, {
    brief: { goal: "orch", repo }, kind: "orchestrate", requestedExecutor: null, timeoutS: 600,
  });
  updateTask(ctx, orch.id, t => { t.state = "running"; });
  insertStep(ctx, {
    runId: own.id, stepId: "work", attempt: 1, branch: "", taskId: stepTask.id, status: stepStatus,
  });
  insertStep(ctx, {
    runId: other.id, stepId: "work", attempt: 1, branch: "", taskId: otherStep.id, status: stepStatus,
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
  if (op === "workflow.validate") return { source: VALID };
  if (op === "run.decide") return { id, kind: "summary", summary: "since you looked" };
  if (op === "step.skip" || op === "step.retry") return { id, step: "work", expect_rev: 1 };
  return { result: { marker: "caller-step" } };
}

function codeOf(error: unknown): string {
  if (error instanceof CoreError) return error.code;
  if (error && typeof error === "object" && "code" in error && typeof error.code === "string") return error.code;
  return "";
}

function workStep(ctx: Ctx, runId: string) {
  return stepsOfRun(ctx, runId).find(step => step.stepId === "work" && step.attempt === 1);
}

async function verdict(ctx: Ctx, op: Op, opParams: Record<string, unknown>, w: World, scope: Scope): Promise<"allow" | "deny"> {
  const target = scope === "own" ? w.own.id : w.other.id;
  const otherId = scope === "own" ? w.other.id : w.own.id;
  const before = JSON.stringify({
    own: stepsOfRun(w.ctx, w.own.id),
    other: stepsOfRun(w.ctx, w.other.id),
    ownSummary: getRun(w.ctx, w.own.id)?.summary,
    otherSummary: getRun(w.ctx, w.other.id)?.summary,
  });
  const unchanged = () => {
    const after = JSON.stringify({
      own: stepsOfRun(w.ctx, w.own.id),
      other: stepsOfRun(w.ctx, w.other.id),
      ownSummary: getRun(w.ctx, w.own.id)?.summary,
      otherSummary: getRun(w.ctx, w.other.id)?.summary,
    });
    expect(after).toBe(before);
  };
  try {
    assertCallerCanInvoke(ctx, op, opParams);
  } catch (error) {
    expect(codeOf(error)).toBe("not_allowed");
    unchanged();
    return "deny";
  }
  const deps = op === "step.retry" ? {
    delegate: async (c: Ctx, input: { brief: { goal: string; repo?: string }; kind?: string | null; title?: string; requestId?: string }) => createTask(c, {
      brief: { goal: input.brief.goal, repo: input.brief.repo ?? "" }, kind: input.kind ?? null, requestedExecutor: null, timeoutS: 60,
      ...(input.requestId !== undefined ? { requestId: input.requestId } : {}),
    }),
  } : undefined;
  try {
    const result = await callOp(ctx, op, opParams, deps);
    if (op === "run.list") {
      const ids = (result as { id: string }[]).map(row => row.id);
      if (!ids.includes(target)) return "deny";
    } else if (op === "run.get") {
      const got = result as { run: { id: string }; decisions?: { reason: string }[] };
      expect(got.run.id).toBe(target);
      const person = !ctx.env.PACER_ROLE && !ctx.env.PACER_RUN_GRANT && !ctx.env.PACER_WORK_GRANT;
      if (person) expect(got.decisions?.some(d => d.reason === w.secret)).toBe(true);
      else expect(got.decisions).toBeUndefined();
    } else if (op === "workflow.list") {
      expect((result as { id: string }[]).some(row => row.id === "t/a")).toBe(true);
    } else if (op === "workflow.validate") {
      expect(result).toEqual({ ok: true, errors: [] });
    } else if (op === "run.decide") {
      expect(getRun(w.ctx, target)?.summary).toBe("since you looked");
      expect(getRun(w.ctx, otherId)?.summary).toBeUndefined();
    } else if (op === "step.skip") {
      expect(workStep(w.ctx, target)?.status).toBe("done");
      expect(workStep(w.ctx, target)?.result).toMatchObject({ skipped: true });
      expect(workStep(w.ctx, otherId)?.status).toBe("failed");
    } else if (op === "step.retry") {
      const rows = stepsOfRun(w.ctx, target).filter(step => step.stepId === "work");
      expect(rows.length).toBeGreaterThan(1);
      expect(stepsOfRun(w.ctx, otherId).filter(step => step.stepId === "work")).toHaveLength(1);
      expect(workStep(w.ctx, otherId)?.status).toBe("failed");
    } else if (op === "step.result") {
      expect(workStep(w.ctx, w.own.id)?.result).toEqual({ marker: "caller-step" });
      expect(workStep(w.ctx, w.other.id)?.result).toBeUndefined();
    }
    return "allow";
  } catch (error) {
    const code = codeOf(error);
    expect(["not_allowed", "not_found"]).toContain(code);
    unchanged();
    return "deny";
  }
}

describe("caller × op × run", () => {
  const cases = CALLERS.flatMap(caller =>
    OPS.flatMap(op => (["own", "other"] as const).map(scope => ({ caller, op, scope }))))
    // step.result has no run id. A second "other" call would write the caller's own step again.
    .filter(row => !(row.op === "step.result" && row.scope === "other"));

  for (const row of cases) {
    test(`${row.caller} ${row.op} ${row.scope} → ${expectVerdict(row.caller, row.op, row.scope)}`, async () => {
      const failed = row.op === "step.skip" || row.op === "step.retry";
      const w = world(row.caller === "step-narrowed", failed ? "failed" : "running");
      const ctx = callerCtx(w, row.caller);
      expect(await verdict(ctx, row.op, params(w, row.op, row.scope), w, row.scope))
        .toBe(expectVerdict(row.caller, row.op, row.scope));
    });
  }
});

test("step.result changes only the caller's step row", async () => {
  const w = world(false);
  const ctx = callerCtx(w, "step");
  const beforeOther = workStep(w.ctx, w.other.id);
  await callOp(ctx, "step.result", { result: { marker: "caller-step" } });
  expect(workStep(w.ctx, w.own.id)?.result).toEqual({ marker: "caller-step" });
  expect(workStep(w.ctx, w.other.id)).toEqual(beforeOther);
  expect(JSON.stringify(workStep(w.ctx, w.other.id)?.result ?? null)).not.toContain("caller-step");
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

test("run show without --json still prints a foreign run when question.list is outside the grant", async () => {
  const w = world(false);
  updateTask(w.ctx, w.stepTaskId, t => { t.state = "running"; });
  registerWork(w.ctx, w.stepTaskId, { allowDelegation: true });
  const grant = issueWorkGrant(w.ctx, w.stepTaskId, 1);
  const step = {
    ...w.ctx,
    env: {
      ...w.ctx.env,
      PACER_API: "inprocess",
      PACER_ROLE: "executor",
      PACER_TASK_ID: w.stepTaskId,
      PACER_WORK_GRANT: grant,
    },
  };
  const shown = await main(["run", "show", w.other.id], step);
  expect(shown.code).toBe(0);
  expect(shown.out).toContain(w.other.id);
  expect(shown.out).not.toContain(w.secret);
  const orch = await main(["run", "show", w.other.id], callerCtx(w, "orchestrator"));
  expect(orch.code).toBe(0);
  expect(orch.out).toContain(w.other.id);
  expect(orch.out).not.toContain(w.secret);
});

test("a plain-mode step uses the CLI read path without a work grant and without person privileges", async () => {
  const w = world(false);
  const env: Ctx["env"] = { ...w.ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: w.stepTaskId };
  delete env.PACER_API;
  const ctx: Ctx = { ...w.ctx, env };
  expect(ctx.env.PACER_WORK_GRANT).toBeUndefined();
  expect(ctx.env.PACER_API).toBeUndefined();
  const shown = await main(["run", "show", w.other.id], ctx);
  expect(shown.code).toBe(0);
  expect(shown.out).toContain(w.other.id);
  expect(shown.out).not.toContain(w.secret);
  const listed = await main(["run", "list"], ctx);
  expect(listed.code).toBe(0);
  expect(listed.out).toContain(w.own.id);
  expect(listed.out).toContain(w.other.id);
  const file = join(w.ctx.home, "wf.yaml");
  writeFileSync(file, VALID);
  const validated = await main(["workflow", "validate", file], ctx);
  expect(validated.code).toBe(0);
  expect(validated.out).toContain("ok");
  const defs = await main(["workflow", "list"], ctx);
  expect(defs.code).toBe(0);
  expect(defs.out).toContain("t/a@1");
  const json = await main(["run", "show", w.other.id, "--json"], ctx);
  expect(json.code).toBe(0);
  expect(json.out).toContain(w.other.id);
  expect(json.out).not.toContain(w.secret);
  const skipped = await main(["step", "skip", w.other.id, "work"], ctx);
  expect(skipped.code).toBe(2);
  expect(workStep(w.ctx, w.other.id)?.status).toBe("running");
});

test("list and get agree for a destination whose tree or project denies run_peer", async () => {
  const ctx = fakeCtx();
  writeStrategy(ctx);
  const repoA = tmpDir();
  const repoB = tmpDir();
  const repoC = tmpDir();
  const keyB = "github.com/example/dest-deny";
  const keyC = "github.com/example/dest-allow";
  const readerTop = createTask(ctx, { brief: { goal: "reader", repo: repoA }, kind: "feature", requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, readerTop.id, t => { t.state = "running"; t.origin = "external:claude-code"; });
  registerWork(ctx, readerTop.id, { allowDelegation: true });
  const step = createTask(ctx, { brief: { goal: "step", repo: repoA }, kind: "research", requestedExecutor: null, timeoutS: 600 });
  registerWork(ctx, step.id, {}, readerTop.id);
  const own = insertRun(ctx, { workflow: "t/a", version: 1, repo: repoA, brief: "own" });
  insertStep(ctx, { runId: own.id, stepId: "work", attempt: 1, branch: "", taskId: step.id, status: "running" });

  const denyRoot = createTask(ctx, { brief: { goal: "deny root", repo: repoB }, kind: "feature", requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, denyRoot.id, t => {
    t.state = "running";
    t.origin = "external:claude-code";
    t.repo = { key: keyB, label: "deny", path: repoB, source: "local" } as typeof t.repo;
    t.messaging = { rules: [{ effect: "deny", relation: ["run_peer"] }] };
  });
  const denied = insertRun(ctx, { workflow: "t/b", version: 1, repo: repoB, brief: "denied", rootTaskId: denyRoot.id });

  const allowRoot = createTask(ctx, { brief: { goal: "allow root", repo: repoC }, kind: "feature", requestedExecutor: null, timeoutS: 600 });
  updateTask(ctx, allowRoot.id, t => {
    t.state = "running";
    t.origin = "external:claude-code";
    t.repo = { key: keyC, label: "allow", path: repoC, source: "local" } as typeof t.repo;
  });
  const allowed = insertRun(ctx, { workflow: "t/c", version: 1, repo: repoC, brief: "allowed", rootTaskId: allowRoot.id });

  const exec = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: step.id } };
  const gotAllowed = await callOp(exec, "run.get", { id: allowed.id }) as { run: { id: string }; decisions?: unknown };
  expect(gotAllowed.run.id).toBe(allowed.id);
  expect(gotAllowed.decisions).toBeUndefined();
  await expect(callOp(exec, "run.get", { id: denied.id })).rejects.toThrow(`unknown run ${denied.id}`);
  const listed = await callOp(exec, "run.list", {}) as { id: string }[];
  const ids = listed.map(row => row.id);
  expect(ids).toContain(own.id);
  expect(ids).toContain(allowed.id);
  expect(ids).not.toContain(denied.id);

  await callOp(ctx, "project.messaging.set", {
    repo: keyC, expect_rev: 0,
    rules: [{ effect: "deny", relation: ["run_peer"] }],
  });
  await expect(callOp(exec, "run.get", { id: allowed.id })).rejects.toThrow(`unknown run ${allowed.id}`);
  const narrowed = await callOp(exec, "run.list", {}) as { id: string }[];
  expect(narrowed.map(row => row.id)).not.toContain(allowed.id);
  expect(narrowed.map(row => row.id)).toContain(own.id);
});

test("a credential is the principal for authorization and redaction on every transport", async () => {
  const w = world(false);
  updateTask(w.ctx, w.stepTaskId, t => { t.state = "running"; });
  registerWork(w.ctx, w.stepTaskId, { allowDelegation: true });
  const grant = issueWorkGrant(w.ctx, w.stepTaskId, 1);
  const noRole = {
    ...w.ctx,
    env: { ...w.ctx.env, PACER_WORK_GRANT: grant, PACER_TASK_ID: undefined, PACER_ROLE: undefined },
  };
  const local = await callOp(noRole, "run.get", { id: w.other.id }) as { run: { id: string }; decisions?: unknown };
  expect(local.run.id).toBe(w.other.id);
  expect(local.decisions).toBeUndefined();

  const mismatched = {
    ...w.ctx,
    env: { ...w.ctx.env, PACER_ROLE: "executor", PACER_WORK_GRANT: grant, PACER_TASK_ID: w.plainTaskId },
  };
  await expect(callOp(mismatched, "run.get", { id: w.other.id })).rejects.toThrow(/Credential does not match the task identity/);

  revokeWorkGrants(w.ctx, w.stepTaskId);
  const stale = {
    ...w.ctx,
    env: { ...w.ctx.env, PACER_ROLE: "executor", PACER_WORK_GRANT: grant, PACER_TASK_ID: w.stepTaskId },
  };
  await expect(callOp(stale, "run.get", { id: w.other.id })).rejects.toThrow(/Expired or revoked work grant/);

  const server = startServer(() => w.ctx, { port: 0, pumpMs: 0 });
  try {
    const live = issueWorkGrant(w.ctx, w.stepTaskId, 1);
    updateTask(w.ctx, w.stepTaskId, t => { t.state = "running"; });
    const httpGet = await fetch(`http://127.0.0.1:${server.port}/v3/ops/run.get`, {
      method: "POST",
      headers: { authorization: `Bearer ${live}` },
      body: JSON.stringify({ id: w.other.id }),
    });
    expect(httpGet.status).toBe(200);
    const body = await httpGet.json() as { result: { run: { id: string }; decisions?: unknown } };
    expect(body.result.run.id).toBe(w.other.id);
    expect(body.result.decisions).toBeUndefined();
    expect(body.result.decisions).toBe(local.decisions);

    revokeWorkGrants(w.ctx, w.stepTaskId);
    const httpStale = await fetch(`http://127.0.0.1:${server.port}/v3/ops/run.get`, {
      method: "POST",
      headers: { authorization: `Bearer ${live}` },
      body: JSON.stringify({ id: w.other.id }),
    });
    expect(httpStale.status).toBe(403);

    const runGrantCtx = callerCtx(w, "orchestrator");
    const httpList = await fetch(`http://127.0.0.1:${server.port}/v3/ops/run.list`, {
      method: "POST",
      headers: { authorization: `Bearer ${runGrantCtx.env.PACER_RUN_GRANT}` },
      body: "{}",
    });
    expect(httpList.status).toBe(200);
    const listed = await httpList.json() as { result: { id: string }[] };
    expect(listed.result.map(row => row.id)).toContain(w.other.id);
    revokeRunGrant(w.ctx, "turn_open");
    const httpRevoked = await fetch(`http://127.0.0.1:${server.port}/v3/ops/run.get`, {
      method: "POST",
      headers: { authorization: `Bearer ${runGrantCtx.env.PACER_RUN_GRANT}` },
      body: JSON.stringify({ id: w.own.id }),
    });
    expect(httpRevoked.status).toBe(403);
    const ambient = {
      ...w.ctx,
      env: {
        ...w.ctx.env,
        PACER_ROLE: "executor",
        PACER_RUN_GRANT: runGrantCtx.env.PACER_RUN_GRANT,
        PACER_TASK_ID: w.stepTaskId,
      },
    };
    await expect(callOp(ambient, "run.get", { id: w.other.id })).rejects.toThrow(/Expired or revoked run grant/);
  } finally {
    await server.stop();
  }
});

function engineDeps(): EngineDeps {
  const byRequest = new Map<string, TaskRecord>();
  return {
    delegate: async (ctx, input) => {
      const prior = input.requestId ? byRequest.get(input.requestId) : undefined;
      if (prior) return readTask(ctx, prior.id) ?? prior;
      const task = createTask(ctx, {
        brief: input.brief,
        kind: input.kind ?? null,
        requestedExecutor: null,
        timeoutS: 600,
        ...(input.requestId !== undefined ? { requestId: input.requestId } : {}),
      });
      if (input.workParent) registerWork(ctx, task.id, input.dispatch ?? {}, input.workParent);
      if (input.requestId) byRequest.set(input.requestId, task);
      return task;
    },
    stopTask: (ctx, id) => { updateTask(ctx, id, t => { t.state = "stopped"; }); },
  };
}

function assertUnstampedRoot(ctx: Ctx, runId: string): void {
  const run = getRun(ctx, runId);
  expect(run?.rootTaskId).toBeTruthy();
  const root = readTask(ctx, run!.rootTaskId!);
  expect(root?.repo).toBeUndefined();
  expect(root?.brief.repo).toBe(run!.repo);
}

function readerOf(ctx: Ctx, runId: string): Ctx {
  const step = stepsOfRun(ctx, runId).find(row => row.taskId);
  expect(step?.taskId).toBeTruthy();
  return { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: step!.taskId } };
}

async function denyProject(ctx: Ctx, repo: string): Promise<void> {
  await callOp(ctx, "project.messaging.set", {
    repo, expect_rev: 0,
    rules: [{ effect: "deny", relation: ["run_peer"] }],
  });
}

test("engine-created roots and root-less runs use the run repository for project policy", async () => {
  const ctx = fakeCtx();
  writeStrategy(ctx);
  installWorkflow(ctx, "t/eng");
  const deps = engineDeps();
  const repoReader = tmpDir();
  const repoDeny = tmpDir();
  const repoAllow = tmpDir();
  const repoBareDeny = tmpDir();
  const repoBareAllow = tmpDir();
  const readerRun = await startRun(ctx, { workflow: "t/eng", repo: repoReader, brief: "reader" }, undefined, deps);
  const deniedRun = await startRun(ctx, { workflow: "t/eng", repo: repoDeny, brief: "denied" }, undefined, deps);
  const allowedRun = await startRun(ctx, { workflow: "t/eng", repo: repoAllow, brief: "allowed" }, undefined, deps);
  assertUnstampedRoot(ctx, readerRun.id);
  assertUnstampedRoot(ctx, deniedRun.id);
  assertUnstampedRoot(ctx, allowedRun.id);
  const bareDeny = insertRun(ctx, {
    workflow: "t/eng", version: 1, repo: repoBareDeny, brief: "bare deny", stepMode: "work_node",
  });
  const bareAllow = insertRun(ctx, {
    workflow: "t/eng", version: 1, repo: repoBareAllow, brief: "bare allow", stepMode: "work_node",
  });
  expect(bareDeny.rootTaskId).toBeUndefined();
  expect(stepsOfRun(ctx, bareDeny.id)).toEqual([]);
  expect(bareAllow.rootTaskId).toBeUndefined();
  await denyProject(ctx, repoDeny);
  await denyProject(ctx, repoBareDeny);
  const exec = readerOf(ctx, readerRun.id);
  const gotAllow = await callOp(exec, "run.get", { id: allowedRun.id }) as { run: { id: string }; decisions?: unknown };
  expect(gotAllow.run.id).toBe(allowedRun.id);
  expect(gotAllow.decisions).toBeUndefined();
  await expect(callOp(exec, "run.get", { id: deniedRun.id })).rejects.toThrow(`unknown run ${deniedRun.id}`);
  const gotBare = await callOp(exec, "run.get", { id: bareAllow.id }) as { run: { id: string } };
  expect(gotBare.run.id).toBe(bareAllow.id);
  await expect(callOp(exec, "run.get", { id: bareDeny.id })).rejects.toThrow(`unknown run ${bareDeny.id}`);
  const listed = await callOp(exec, "run.list", {}) as { id: string }[];
  const ids = listed.map(row => row.id);
  expect(ids).toContain(readerRun.id);
  expect(ids).toContain(allowedRun.id);
  expect(ids).toContain(bareAllow.id);
  expect(ids).not.toContain(deniedRun.id);
  expect(ids).not.toContain(bareDeny.id);

  await denyProject(ctx, repoReader);
  await expect(callOp(exec, "run.get", { id: allowedRun.id })).rejects.toThrow(`unknown run ${allowedRun.id}`);
  await expect(callOp(exec, "run.get", { id: bareAllow.id })).rejects.toThrow(`unknown run ${bareAllow.id}`);
  const narrowed = await callOp(exec, "run.list", {}) as { id: string }[];
  const narrowedIds = narrowed.map(row => row.id);
  expect(narrowedIds).toContain(readerRun.id);
  expect(narrowedIds).not.toContain(allowedRun.id);
  expect(narrowedIds).not.toContain(bareAllow.id);
  expect(narrowedIds).not.toContain(deniedRun.id);
});

test("an engine-created root follows project policy for the repository origin", async () => {
  const ctx = fakeCtx({ run: realRun });
  writeStrategy(ctx);
  installWorkflow(ctx, "t/origin");
  const deps = engineDeps();
  const readerRepo = gitRepo();
  const destRepo = gitRepo();
  Bun.spawnSync(["git", "-C", destRepo, "remote", "add", "origin", "https://github.com/example/dest-deny.git"]);
  const reader = await startRun(ctx, { workflow: "t/origin", repo: readerRepo, brief: "reader" }, undefined, deps);
  const dest = await startRun(ctx, { workflow: "t/origin", repo: destRepo, brief: "dest" }, undefined, deps);
  expect(readTask(ctx, dest.rootTaskId!)?.repo).toBeUndefined();
  await denyProject(ctx, destRepo);
  const exec = readerOf(ctx, reader.id);
  await expect(callOp(exec, "run.get", { id: dest.id })).rejects.toThrow(`unknown run ${dest.id}`);
  const listed = await callOp(exec, "run.list", {}) as { id: string }[];
  const ids = listed.map(row => row.id);
  expect(ids).toContain(reader.id);
  expect(ids).not.toContain(dest.id);
});

async function setRules(ctx: Ctx, repo: string, effect: "allow" | "deny"): Promise<{ repo: string }> {
  return await callOp(ctx, "project.messaging.set", {
    repo, expect_rev: 0, rules: [{ effect, relation: ["run_peer"] }],
  }) as { repo: string };
}

/** Sync filesystem and process calls whose arguments name `root` or a path inside it. */
async function withoutSyncRepoIO(roots: string[], body: () => Promise<void>): Promise<void> {
  const calls: { api: string; args: unknown[] }[] = [];
  const spies: { mockRestore(): void }[] = [];
  const watch = (object: object, name: string) => {
    const original = (object as Record<string, (...args: unknown[]) => unknown>)[name];
    if (typeof original !== "function") return;
    spies.push(spyOn(object, name as never).mockImplementation(((...args: unknown[]) => {
      calls.push({ api: name, args });
      return original.apply(object, args);
    }) as never));
  };
  try {
    watch(fs.realpathSync, "native");
    for (const name of ["existsSync", "statSync", "lstatSync", "realpathSync", "readFileSync", "openSync", "readdirSync", "accessSync"]) {
      watch(fs, name);
    }
    for (const name of ["execFileSync", "spawnSync"]) watch(cp, name);
    watch(Bun, "spawnSync");
    await body();
    const touches = (value: unknown): boolean => {
      if (typeof value === "string") {
        const path = resolve(value);
        return roots.some(root => path === root || path.startsWith(root + sep));
      }
      if (value instanceof URL) return touches(value.pathname);
      if (Buffer.isBuffer(value)) return touches(value.toString());
      if (Array.isArray(value)) return value.some(touches);
      if (value && typeof value === "object") return Object.values(value).some(touches);
      return false;
    };
    expect(calls.filter(call => call.args.some(touches))).toEqual([]);
  } finally {
    for (const spy of spies.reverse()) spy.mockRestore();
  }
}

test("a nested repository keeps its own project policy when the parent is registered", async () => {
  const ctx = fakeCtx({ run: realRun });
  writeStrategy(ctx);
  installWorkflow(ctx, "t/nest");
  const deps = engineDeps();
  const parent = gitRepo();
  expect(Bun.spawnSync(["git", "-C", parent, "remote", "add", "origin", "https://github.com/example/parent.git"]).exitCode).toBe(0);
  const parentRef = await resolveRepo(ctx, parent);
  const nested = join(parent, "nested");
  mkdirSync(nested);
  expect(Bun.spawnSync(["git", "-C", nested, "init", "-q", "-b", "main"]).exitCode).toBe(0);
  expect(Bun.spawnSync(["git", "-C", nested, "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "--allow-empty", "-m", "init"]).exitCode).toBe(0);
  expect(Bun.spawnSync(["git", "-C", nested, "remote", "add", "origin", "https://github.com/example/nested.git"]).exitCode).toBe(0);
  const readerRepo = gitRepo();
  const reader = await startRun(ctx, { workflow: "t/nest", repo: readerRepo, brief: "reader" }, undefined, deps);
  const parentRun = await startRun(ctx, { workflow: "t/nest", repo: parent, brief: "parent" }, undefined, deps);
  const nestedRun = await startRun(ctx, { workflow: "t/nest", repo: nested, brief: "nested" }, undefined, deps);
  const bareNested = insertRun(ctx, {
    workflow: "t/nest", version: 1, repo: nested, brief: "bare nested", stepMode: "work_node",
  });
  expect(readTask(ctx, nestedRun.rootTaskId!)?.repo).toBeUndefined();
  expect(bareNested.rootTaskId).toBeUndefined();
  const parentPolicy = await setRules(ctx, parent, "deny");
  const nestedPolicy = await setRules(ctx, nested, "allow");
  // Remember the reader path too, so the later read can reuse stored identity.
  await callOp(ctx, "project.messaging.get", { repo: readerRepo });
  expect(parentPolicy.repo).toBe(parentRef.key);
  expect(parentPolicy.repo).toBe("github.com/example/parent");
  expect(nestedPolicy.repo).toBe("github.com/example/nested");
  expect(nestedPolicy.repo).not.toBe(parentRef.key);
  const exec = readerOf(ctx, reader.id);
  const gitCalls: string[][] = [];
  const inner = ctx.run;
  ctx.run = (argv, timeoutMs, o) => {
    gitCalls.push(argv);
    return inner(argv, timeoutMs, o);
  };
  await withoutSyncRepoIO([parent, nested, readerRepo], async () => {
    await expect(callOp(exec, "run.get", { id: parentRun.id })).rejects.toThrow(`unknown run ${parentRun.id}`);
    const got = await callOp(exec, "run.get", { id: nestedRun.id }) as { run: { id: string } };
    expect(got.run.id).toBe(nestedRun.id);
    const gotBare = await callOp(exec, "run.get", { id: bareNested.id }) as { run: { id: string } };
    expect(gotBare.run.id).toBe(bareNested.id);
    const listed = await callOp(exec, "run.list", {}) as { id: string }[];
    const ids = listed.map(row => row.id);
    expect(ids).toContain(reader.id);
    expect(ids).toContain(nestedRun.id);
    expect(ids).toContain(bareNested.id);
    expect(ids).not.toContain(parentRun.id);
  });
  expect(gitCalls).toEqual([]);
});

test("a linked checkout uses the main repository project policy", async () => {
  const ctx = fakeCtx({ run: realRun });
  writeStrategy(ctx);
  installWorkflow(ctx, "t/link");
  const deps = engineDeps();
  const main = gitRepo();
  expect(Bun.spawnSync(["git", "-C", main, "remote", "add", "origin", "https://github.com/example/linked.git"]).exitCode).toBe(0);
  const mainRef = await resolveRepo(ctx, main);
  const wt = join(tmpDir(), "linked");
  expect(Bun.spawnSync(["git", "-C", main, "worktree", "add", "-b", "feature", wt]).exitCode).toBe(0);
  const readerRepo = gitRepo();
  const otherRepo = gitRepo();
  const reader = await startRun(ctx, { workflow: "t/link", repo: readerRepo, brief: "reader" }, undefined, deps);
  const linked = await startRun(ctx, { workflow: "t/link", repo: wt, brief: "linked" }, undefined, deps);
  const other = await startRun(ctx, { workflow: "t/link", repo: otherRepo, brief: "other" }, undefined, deps);
  expect(readTask(ctx, linked.rootTaskId!)?.repo).toBeUndefined();
  // Saved against the main checkout. The worktree path itself was never stored,
  // so the read has to resolve it with the same identity the policy API uses.
  const savedOnMain = await setRules(ctx, main, "deny");
  expect(savedOnMain.repo).toBe(mainRef.key);
  expect(savedOnMain.repo).toBe("github.com/example/linked");
  await callOp(ctx, "project.messaging.get", { repo: readerRepo });
  await callOp(ctx, "project.messaging.get", { repo: otherRepo });
  const exec = readerOf(ctx, reader.id);
  await withoutSyncRepoIO([main, wt, readerRepo, otherRepo], async () => {
    await expect(callOp(exec, "run.get", { id: linked.id })).rejects.toThrow(`unknown run ${linked.id}`);
    const got = await callOp(exec, "run.get", { id: other.id }) as { run: { id: string } };
    expect(got.run.id).toBe(other.id);
    const listed = await callOp(exec, "run.list", {}) as { id: string }[];
    const ids = listed.map(row => row.id);
    expect(ids).toContain(reader.id);
    expect(ids).toContain(other.id);
    expect(ids).not.toContain(linked.id);
    const viaWorktree = await callOp(ctx, "project.messaging.get", { repo: wt }) as { repo: string };
    expect(viaWorktree.repo).toBe(savedOnMain.repo);
  });
});
