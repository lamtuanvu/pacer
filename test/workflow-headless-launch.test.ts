// Tasks a workflow delegates to an executor launch headless, whatever the strategy
// or runner default says. Tasks delegated outside workflows keep the configured mode.
import { expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { defaultHooks } from "../src/classify/hooks";
import { loadStrategy } from "../src/config/strategy";
import { ensureRunnerIntegration } from "../src/core/integrations";
import { retry } from "../src/core/tasks";
import { reviewWork } from "../src/core/work";
import { callOp } from "../src/api/ops";
import {
  STRICT_INTERACTIVE_REASON, certifyExecutor, enforcementDiagnostics, enforcementExclusion, resolveEnforcementTarget,
} from "../src/dispatch/enforcement";
import { getWork, issueWorkGrant, registerWork } from "../src/dispatch/work";
import { selectBackend } from "../src/exec/backend";
import { runnerEnv } from "../src/exec/launch";
import { sendMessage } from "../src/messaging/send";
import { runTask } from "../src/tasks/runner";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import type { TaskRecord } from "../src/tasks/types";
import { onTaskSettled, recordStepResult, startRun } from "../src/workflow/engine";
import { isWorkflowExecutorTask } from "../src/workflow/step-task";
import type { WorkflowDef } from "../src/workflow/schema";
import { addDefinition, stepByTask, stepsOfRun } from "../src/workflow/store";
import { eligibility } from "./fixtures/eligibility";
import { fakeCtx, realRun } from "./helpers";

/** A fake claude that answers --version and prints every argument it was launched with. */
const CLAUDE = "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.281 (Claude Code)'; exit 0; fi\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done\nexit 0\n";

/** `session` is the runner's own setting; undefined leaves the interactive default. */
const strategyText = (session?: "interactive", backend?: "orca") => JSON.stringify({
  planner: { agent: "codex", account: "codex" },
  accounts: { codex: { kind: "codex" }, claude: { kind: "claude", usage: "unmetered" } },
  runners: { "claude-code": { agent: "claude-code", account: "claude", ...(session ? { session } : {}),
    models: [{ id: "provider/fixture", tier: "small" }] } },
  routing: [{ default: ["claude-code"] }],
  execution: { worktree: "current", ...(backend ? { backend } : {}) },
  dispatch: { timeoutMs: 5000, steps: [{ id: "fixture", capacity: "unknown" }] },
});

function fixture(session?: "interactive") {
  const home = realpathSync(mkdtempSync(join(tmpdir(), "pacer-wf-headless-")));
  const pacerHome = join(home, ".pacer"), repo = join(home, "repo"), bin = join(home, "bin");
  for (const dir of [pacerHome, repo, bin]) mkdirSync(dir, { mode: 0o700 });
  writeFileSync(join(pacerHome, "strategy.yaml"), strategyText(session), { mode: 0o600 });
  writeFileSync(join(bin, "claude"), CLAUDE, { mode: 0o700 });
  Bun.spawnSync(["git", "init", "-q", "-b", "main"], { cwd: repo });
  Bun.spawnSync(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
    "commit", "-q", "--allow-empty", "-m", "init"], { cwd: repo });
  const ctx = { ...fakeCtx({ home, pacerHome, now: Date.now() / 1000, env: { PATH: `${bin}:${process.env.PATH}` },
    which: name => name === "claude" ? join(bin, name) : null }), run: realRun };
  return { ctx, repo, cleanup: () => rmSync(home, { recursive: true, force: true }) };
}
type Fixture = ReturnType<typeof fixture>;

/** Certify the runner's headless launch, the only launch native control can be proven for. */
async function certifyHeadless({ ctx, repo }: Fixture) {
  const strategy = loadStrategy(ctx), runner = strategy.runners["claude-code"]!;
  await ensureRunnerIntegration(ctx, runner);
  await runnerEnv(ctx, runner);
  const headless = { ...strategy, providers: { ...strategy.providers,
    "claude-code": { ...strategy.providers["claude-code"]!, session: "headless" as const } } };
  const target = await resolveEnforcementTarget(ctx, headless, "claude-code", repo);
  await certifyExecutor(ctx, target, async () => ({ attempted: true, blocked: true, childStarted: false }));
}

const deps = {
  loadStrategy,
  computeStatus: async () => ({ generatedAt: Date.now() / 1000, strategy: "default", planner: "codex",
    mode: "normal" as const, disabled: false, calendarPace: true, accounts: [],
    providers: ["codex", "claude-code"].map(id => ({ id, eligibility: eligibility(), usage: "quota" as const, windows: [],
      binding: null, verdict: "ON_PACE" as const, installed: true, stale: false })),
    executors: { ranked: [], excluded: [] } }),
  hooks: { ...defaultHooks, taskKind: async () => "research" },
  verifyRepo: async () => ({ files: "(no changes)" }),
};

const agentStep: WorkflowDef = {
  id: "t/headless-agent", version: 1,
  steps: { one: { type: "agent", kind: "research", difficulty: "simple", prompt: "One" }, done: { type: "end" } },
  edges: [{ from: "one", to: "done" }],
  entry: "one",
};
const fanout: WorkflowDef = {
  id: "t/headless-fanout", version: 1,
  steps: {
    spread: { type: "fanout", branches: ["a", "b"], join: "all",
      each: { type: "agent", kind: "research", difficulty: "simple", prompt: "Branch {{branch}}" } },
    done: { type: "end" },
  },
  edges: [{ from: "spread", to: "done" }],
  entry: "spread",
};

/** The task ids the engine delegates for a new run's first step; no runner process is spawned. */
async function stepTasks({ ctx, repo }: Fixture, def: WorkflowDef): Promise<string[]> {
  addDefinition(ctx, def, "source");
  const run = await startRun(ctx, { workflow: def.id, repo, brief: "B" }, () => {});
  const ids = stepsOfRun(ctx, run.id).flatMap(step => step.taskId ? [step.taskId] : []);
  expect(ids.length).toBeGreaterThan(0);
  return ids;
}

const launch = (f: Fixture, id: string) => runTask({ ...f.ctx, now: Date.now() / 1000 }, id, deps);

function expectHeadlessDone(result: TaskRecord) {
  expect(result.result?.report ?? result.queue?.detail).not.toContain(STRICT_INTERACTIVE_REASON);
  expect(result.queue).toBeUndefined();
  expect(result.state).toBe("done");
  expect(result.interactive).toBe(false);
  expect(result.run?.session).toBeUndefined();
  const argv = readFileSync(join(result.run!.dir, "stdout"), "utf8").split("\n");
  expect(argv).toContain("-p");
  expect(argv).toContain("--settings");
}

for (const session of [undefined, "interactive"] as const) {
  const label = session ? "an explicit session: interactive runner" : "the default launch mode";
  test(`a strict workflow step launches headless under ${label}`, async () => {
    const f = fixture(session);
    try {
      await certifyHeadless(f);
      const [id] = await stepTasks(f, agentStep);
      expect(getWork(f.ctx, id!)?.options.delegationEnforcement).toBe("strict");
      expectHeadlessDone(await launch(f, id!));
    } finally { f.cleanup(); }
  });
}

test("strict fan-out branches launch headless", async () => {
  const f = fixture("interactive");
  try {
    await certifyHeadless(f);
    const ids = await stepTasks(f, fanout);
    expect(ids).toHaveLength(2);
    for (const id of ids) expectHeadlessDone(await launch(f, id));
  } finally { f.cleanup(); }
});

test("a follow-up message resumes a workflow step headless", async () => {
  const f = fixture("interactive");
  try {
    await certifyHeadless(f);
    const [id] = await stepTasks(f, agentStep);
    expectHeadlessDone(await launch(f, id!));
    const sent = await sendMessage({ ...f.ctx, now: Date.now() / 1000 }, { to: `task:${id}`, body: "one more thing" },
      { appAuthenticated: true, spawnRunner: () => 1 });
    expect(sent.delivery).toBe("turn_started");
    expect(readTask(f.ctx, id!)?.pendingTurn).toBeDefined();
    const second = await launch(f, id!);
    expectHeadlessDone(second);
    expect(second.attempts).toHaveLength(2);
    expect(readFileSync(join(second.run!.dir, "stdout"), "utf8")).toContain("--resume");
  } finally { f.cleanup(); }
});

/** Strip what this version stores, leaving a task as an older version wrote it. */
function asStoredBefore({ ctx }: Fixture, id: string) {
  updateTask(ctx, id, t => { delete t.workflowStep; delete t.interactive; });
}

test("a step task stored before this rule, and its retry on another request, launch headless", async () => {
  const f = fixture("interactive");
  try {
    await certifyHeadless(f);
    const [id] = await stepTasks(f, agentStep);
    asStoredBefore(f, id!);
    expectHeadlessDone(await launch(f, id!));
    asStoredBefore(f, id!);
    const { retry: next } = await retry(f.ctx, id!, { executor: "claude-code" }, { spawnRunner: () => {} });
    expect(next.requestId).toBeUndefined();
    expect(readTask(f.ctx, next.id)?.interactive).toBe(false);
    expect(getWork(f.ctx, next.id)).toBeDefined();
    expectHeadlessDone(await launch(f, next.id));
  } finally { f.cleanup(); }
});

/** A running step task asks for a child through its own work grant, as `dispatch.child` does. */
async function childOf(f: Fixture, parent: string, executor?: string) {
  updateTask(f.ctx, parent, t => { t.state = "running"; });
  const ctx = { ...f.ctx, now: Date.now() / 1000 };
  const grant = issueWorkGrant(ctx, parent, 1);
  const granted = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_WORK_GRANT: grant } };
  const child = await callOp(granted, "dispatch.child", { goal: "child work", requestId: "child-1", difficulty: "simple",
    ...(executor ? { executor } : {}) }, { spawnRunner: () => 1 }) as { task_id: string };
  return { id: child.task_id, granted };
}

for (const pinned of [true, false]) {
  const route = pinned ? "a pinned" : "a routed";
  test(`a child a workflow step delegates to ${route} executor launches headless and the step settles`, async () => {
    const f = fixture();
    try {
      await certifyHeadless(f);
      const [parent] = await stepTasks(f, agentStep);
      const child = await childOf(f, parent!, pinned ? "claude-code" : undefined);
      expect(readTask(f.ctx, child.id)?.interactive).toBe(false);
      const done = await launch(f, child.id);
      expectHeadlessDone(done);
      await reviewWork({ ...child.granted, now: Date.now() / 1000 }, child.id, true, undefined, readTask(f.ctx, child.id)!.rev);
      // The step reports its result as `pacer step result` does, then its attempt ends.
      recordStepResult({ ...f.ctx, now: Date.now() / 1000 }, parent!, { ok: true });
      const settled = await launch(f, parent!);
      expectHeadlessDone(settled);
      await onTaskSettled({ ...f.ctx, now: Date.now() / 1000 }, parent!, () => {});
      expect(stepByTask(f.ctx, parent!)?.error).toBeUndefined();
      expect(stepByTask(f.ctx, parent!)?.status).toBe("done");
    } finally { f.cleanup(); }
  });
}

test("a child of a step task, both stored before this rule, launches headless", async () => {
  const f = fixture("interactive");
  try {
    await certifyHeadless(f);
    const [parent] = await stepTasks(f, agentStep);
    asStoredBefore(f, parent!);
    const child = await childOf(f, parent!);
    asStoredBefore(f, child.id);
    expectHeadlessDone(await launch(f, child.id));
  } finally { f.cleanup(); }
});

const CLAIM = "wf:r-claimed:one:1:";

test("a delegation that claims a step's request id gets no workflow treatment", async () => {
  const f = fixture("interactive");
  try {
    await certifyHeadless(f);
    const sent = await callOp(f.ctx, "task.delegate", { goal: "claimed", repo: f.repo, request_id: CLAIM, executor: "claude-code",
      difficulty: "simple", workflowStep: true }, { appAuthenticated: true, spawnRunner: () => 1 }) as { task_id: string };
    const task = readTask(f.ctx, sent.task_id)!;
    expect(task.workflowStep).toBeUndefined();
    expect(task.interactive).toBeUndefined();
    expect(isWorkflowExecutorTask(f.ctx, task.id)).toBe(false);
    const result = await launch(f, task.id);
    expect(result.interactive).toBeUndefined();
    expect(result.state).toBe("failed");
    expect(result.result?.report).toBe(`claude-code: ${STRICT_INTERACTIVE_REASON}`);
  } finally { f.cleanup(); }
});

test("a submitted work item and its child cannot claim workflow treatment", async () => {
  const f = fixture("interactive");
  try {
    await certifyHeadless(f);
    const sent = await callOp(f.ctx, "dispatch.submit", { goal: "claimed root", repo: f.repo, requestId: CLAIM,
      executor: "claude-code", workflowStep: true, options: { difficulty: "simple", allowDelegation: true } },
      { spawnRunner: () => 1 }) as { task_id: string };
    const child = await childOf(f, sent.task_id, "claude-code");
    for (const id of [child.id, sent.task_id]) {
      expect(isWorkflowExecutorTask(f.ctx, id)).toBe(false);
      const result = await launch(f, id);
      expect(result.interactive).toBeUndefined();
      expect(result.state).toBe("failed");
      expect(result.result?.report).toBe(`claude-code: ${STRICT_INTERACTIVE_REASON}`);
    }
  } finally { f.cleanup(); }
});

test("a workflow step keeps off an Orca backend, which hosts interactive runs", async () => {
  const f = fixture();
  try {
    writeFileSync(join(f.ctx.pacerHome, "strategy.yaml"), strategyText(undefined, "orca"));
    const strategy = loadStrategy(f.ctx);
    const orca = { id: "orca", available: async () => true, runAttempt: async () => { throw Error("Orca ran a headless launch"); } };
    expect((await selectBackend(f.ctx, strategy, [orca], "claude-code")).id).toBe("orca");
    const chosen = await selectBackend(f.ctx, strategy, [orca], "claude-code", { mode: "headless", explicit: true });
    expect(chosen.id).toBe("direct");
    expect(chosen.note).toContain("headless launch mode");
  } finally { f.cleanup(); }
});

for (const session of [undefined, "interactive"] as const) {
  const label = session ? "an explicit session: interactive runner" : "the default launch mode";
  test(`a strict task outside a workflow is still refused under ${label}`, async () => {
    const f = fixture(session);
    try {
      await certifyHeadless(f);
      const created = createTask(f.ctx, { brief: { goal: "strict fixture", repo: f.repo }, kind: null,
        requestedExecutor: "claude-code", timeoutS: 30, placement: { requested: "current" } });
      registerWork(f.ctx, created.id, { difficulty: "simple" });
      const result = await launch(f, created.id);
      expect(result.state).toBe("failed");
      expect(result.result?.report).toBe(`claude-code: ${STRICT_INTERACTIVE_REASON}`);
      expect(result.interactive).toBeUndefined();
      expect(result.attempts).toHaveLength(0);
      expect(await enforcementExclusion(f.ctx, loadStrategy(f.ctx), "claude-code", f.repo)).toBe(STRICT_INTERACTIVE_REASON);
    } finally { f.cleanup(); }
  });
}

test("a cooperative task outside a workflow still launches in the configured interactive mode", async () => {
  const f = fixture();
  try {
    const created = createTask(f.ctx, { brief: { goal: "plain", repo: f.repo }, kind: null,
      requestedExecutor: "claude-code", timeoutS: 5, placement: { requested: "current" } });
    updateTask(f.ctx, created.id, task => { task.origin = "external:claude-code"; });
    const result = await launch(f, created.id);
    expect(result.interactive).toBeUndefined();
    expect(result.run?.session).toBe("interactive");
  } finally { f.cleanup(); }
});

test("native control is certified for the headless launch when the runner is configured interactive", async () => {
  const f = fixture("interactive");
  try {
    await certifyHeadless(f);
    const { runners } = await enforcementDiagnostics(f.ctx, loadStrategy(f.ctx), f.repo);
    expect(runners.find(row => row.runner === "claude-code")).toMatchObject({ runner: "claude-code", probeSupported: true, unsupportedReason: null, state: "certified" });
  } finally { f.cleanup(); }
});
