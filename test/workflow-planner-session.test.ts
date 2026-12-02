// Planner-session resume: the first orchestrator turn starts a native session,
// later turns resume it through the runner's resume launch, and a turn that
// cannot resume falls back to a fresh handover. run.set_planner always starts over.
import { describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fakeCtx, tmpDir } from "./helpers";
import type { Ctx } from "../src/types";
import type { SpawnRunner } from "../src/tasks/api";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { runCmd } from "../src/commands/run";
import { planOrchestratorLaunch } from "../src/exec/orchestrator-launch";
import { resumeRejected } from "../src/workflow/planner-session";
import { EXECUTOR_ARGV_BYTES, headlessTurnPath } from "../src/exec/launch";
import { planOwnedLaunch } from "../src/plugins/executor-launch-plan";
import { loadStrategy } from "../src/config/strategy";
import { validateExecution } from "../src/config/execution";
import { callOp } from "../src/api/ops";
import {
  addDefinition, getRun, insertRun, listDecisions, workflowDatabase,
} from "../src/workflow/store";
import { addWakeup, claimedWakeups } from "../src/workflow/wakeups";
import { adoptDiscoveredPlannerSession, settleTurn, startTurn } from "../src/workflow/orchestrator";
import { COALESCE_WINDOW_S, parseSpent } from "../src/workflow/budget";
import type { WorkflowDef } from "../src/workflow/schema";
import type { ProviderCfg } from "../src/config/strategy";

const NOW = 1_700_000_000;
const READY = NOW + COALESCE_WINDOW_S;

const chain: WorkflowDef = {
  id: "t/orch-chain",
  version: 1,
  entry: "one",
  steps: {
    one: { type: "agent", kind: "research", prompt: "One" },
    two: { type: "end" },
  },
  edges: [{ from: "one", to: "two", when: "result.ok == true" }],
};

function writePlanner(ctx: Ctx, agent = "claude-code"): void {
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), `planner: ${agent}\nproviders:\n  ${agent}: {}\n  codex: {}\n`);
}

function claudeCfg(): ProviderCfg {
  return {
    id: "claude-code", via: null, model: null, usage: "quota", allowPaid: false,
    cooldownS: 0, quotaSource: null, weeklyTokens: null, weeklyUsd: null,
  };
}

async function firstTurn(ctx: Ctx, spawn: SpawnRunner = () => 1) {
  writePlanner(ctx);
  addDefinition(ctx, chain, "source");
  const run = insertRun(ctx, { workflow: "t/orch-chain", version: 1, repo: tmpDir(), brief: "secret brief" });
  addWakeup(workflowDatabase(ctx), {
    runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
  });
  const turn = await startTurn(ctx, run.id, { spawn, plannerEligible: () => true });
  expect(turn).not.toBeNull();
  return { runId: run.id, turn: turn! };
}

describe("orchestrator launch uses the runner resume path", () => {
  test("a resumed session uses headless resume; a fresh session assigns the id", () => {
    expect(headlessTurnPath({ id: "claude-code", via: null })).toBe("resume");
    expect(headlessTurnPath({ id: "agy", via: null })).toBe("replay");
    const resumed = planOrchestratorLaunch(claudeCfg(), { id: "sess-1", resume: true }, "wake", "/repo", "/run", "task");
    expect(resumed.argv).toContain("--resume");
    expect(resumed.argv).toContain("sess-1");
    expect(resumed.argv).not.toContain("--session-id");
    const fresh = planOrchestratorLaunch(claudeCfg(), { id: "sess-2", resume: false }, "wake", "/repo", "/run", "task");
    expect(fresh.argv).toContain("--session-id");
    expect(fresh.argv).toContain("sess-2");
    expect(fresh.argv).not.toContain("--resume");
  });

  test("an owned orchestrator launch spills an oversize prompt and keeps the session flag", async () => {
    const bin = tmpDir();
    writeFileSync(join(bin, "claude"), "#!/bin/sh\nexit 0\n");
    chmodSync(join(bin, "claude"), 0o755);
    const ctx = fakeCtx({ now: NOW, env: { PATH: `${bin}:${process.env.PATH ?? ""}`, HOME: process.env.HOME } });
    writePlanner(ctx);
    const repo = tmpDir();
    const created = createTask(ctx, {
      brief: { goal: "orch", repo }, kind: "orchestrate", requestedExecutor: null, timeoutS: 600,
    });
    const task = updateTask(ctx, created.id, t => {
      t.orchestratorSession = { id: "sess-spill", resume: true };
    });
    const brief = `wake ${"y".repeat(8000)}`;
    const plan = await planOwnedLaunch(ctx, {
      cfg: { ...loadStrategy(ctx).providers["claude-code"]!, session: "headless" },
      task, execution: validateExecution(undefined), placement: "current",
      workdir: repo, dir: tmpDir(), brief, repoRoots: [repo],
    });
    if (plan.refused !== undefined) throw new Error(plan.refused);
    expect(plan.files.some(file => file.name === "prompt.md" && file.content.includes(brief))).toBe(true);
    expect(plan.launch.argv.every(arg => Buffer.byteLength(arg, "utf8") <= EXECUTOR_ARGV_BYTES)).toBe(true);
    expect(plan.launch.argv).toContain("--resume");
    expect(plan.launch.argv).toContain("sess-spill");
    expect(plan.launch.argv.join("\n")).not.toContain(brief.slice(0, 80));
  });

  test("an owned OpenCode orchestrator turn resumes the session its previous launch created", async () => {
    const bin = tmpDir();
    const repo = tmpDir();
    const ctx = fakeCtx({ now: NOW, env: { PATH: `${bin}:${process.env.PATH ?? ""}`, HOME: process.env.HOME } });
    mkdirSync(ctx.pacerHome, { recursive: true });
    writeFileSync(join(ctx.pacerHome, "strategy.yaml"),
      "planner: claude-code\nproviders:\n  claude-code: {}\n  local: { via: opencode, model: ollama/q, usage: unmetered }\n");
    const created = createTask(ctx, {
      brief: { goal: "orch", repo }, kind: "orchestrate", requestedExecutor: null, timeoutS: 600,
    });
    writeFileSync(join(bin, "opencode"), `#!/bin/sh
if [ "$1" = "session" ]; then
  printf '%s\\n' '[{"id":"oc-sess-1","title":"pacer ${created.id}"}]'
  exit 0
fi
exit 0
`);
    chmodSync(join(bin, "opencode"), 0o755);
    const plan = await planOwnedLaunch(ctx, {
      cfg: { ...claudeCfg(), id: "local", via: "opencode", model: "ollama/q", session: "headless" },
      task: created, execution: validateExecution(undefined), placement: "current",
      workdir: repo, dir: tmpDir(), brief: "wake", repoRoots: [repo],
    });
    if (plan.refused !== undefined) throw new Error(plan.refused);
    expect(plan.agentSession).toEqual({ id: "oc-sess-1", source: "lookup" });
    expect(plan.launch.argv).toContain("--session");
    expect(plan.launch.argv).toContain("oc-sess-1");
  });
});

describe("planner session across orchestrator turns", () => {
  test("the first turn starts a fresh session and stores it", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    expect(turn.sessionId).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/);
    expect(getRun(ctx, runId)!.sessionId).toBe(turn.sessionId);
    const task = readTask(ctx, turn.taskId!)!;
    expect(task.orchestratorSession).toEqual({ id: turn.sessionId!, resume: false });
    expect(task.brief.goal).not.toContain("planner handover");
    expect(parseSpent(getRun(ctx, runId)!.spent).orchestratorTurns).toBe(1);
  });

  test("a later turn resumes the stored session and counts the budget once", async () => {
    const ctx = fakeCtx({ now: NOW });
    const spawn: SpawnRunner = () => 1;
    const { runId, turn } = await firstTurn(ctx, spawn);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, { spawn, plannerEligible: () => true });
    expect(again).not.toBeNull();
    expect(again!.sessionId).toBe(turn.sessionId);
    const task = readTask(ctx, again!.taskId!)!;
    expect(task.orchestratorSession).toEqual({ id: turn.sessionId!, resume: true });
    expect(task.brief.goal).not.toContain("planner handover");
    expect(parseSpent(getRun(ctx, runId)!.spent).orchestratorTurns).toBe(2);
    expect(listDecisions(ctx, runId).some(d => d.kind === "session_fallback")).toBe(false);
  });

  test("a runner that cannot resume falls back to a fresh handover and run show says why", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, {
      spawn: () => 1,
      plannerEligible: () => true,
      runnerSupportsResume: () => false,
    });
    expect(again!.sessionId).not.toBe(turn.sessionId);
    const task = readTask(ctx, again!.taskId!)!;
    expect(task.orchestratorSession?.resume).toBe(false);
    expect(task.brief.goal).toContain("planner handover");
    expect(Buffer.byteLength(task.brief.goal, "utf8")).toBeLessThanOrEqual(32 * 1024);
    const decision = listDecisions(ctx, runId).find(d => d.kind === "session_fallback");
    expect(decision?.reason).toContain("cannot resume");
    const shown = await runCmd(["show", runId], ctx);
    expect(shown.out).toContain(decision!.reason);
    expect(shown.out).toContain(again!.sessionId!);
  });

  test("a stored session that is not resumable falls back to a fresh handover", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, {
      spawn: () => 1,
      plannerEligible: () => true,
      sessionResumable: () => false,
    });
    expect(again!.sessionId).not.toBe(turn.sessionId);
    expect(readTask(ctx, again!.taskId!)!.brief.goal).toContain("planner handover");
    expect(listDecisions(ctx, runId).some(d => d.kind === "session_fallback" && /not resumable|gone/i.test(d.reason))).toBe(true);
    expect(parseSpent(getRun(ctx, runId)!.spent).orchestratorTurns).toBe(2);
  });

  test("run.set_planner starts a new session with the handover", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    const rev = getRun(ctx, runId)!.rev;
    await callOp(ctx, "run.set_planner", { id: runId, planner: "codex", expect_rev: rev });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, runId, { spawn: () => 1, plannerEligible: () => true });
    expect(again!.sessionId).toBeUndefined();
    expect(getRun(ctx, runId)!.sessionId).toBeUndefined();
    expect(readTask(ctx, again!.taskId!)!.orchestratorSession).toBeUndefined();
    expect(readTask(ctx, again!.taskId!)!.brief.goal).toContain("planner handover");
    await settleTurn({ ...ctx, now: READY + 1 }, again!.id, { outcome: "done" });
    expect(getRun(ctx, runId)!.planner).toBe("codex");
    expect(getRun(ctx, runId)!.pendingPlanner).toBeUndefined();
  });

  test("a failed resume does not lose the wake-up and does not count the budget twice", async () => {
    const ctx = fakeCtx({ now: NOW });
    const { runId, turn } = await firstTurn(ctx);
    await settleTurn(ctx, turn.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    let launches = 0;
    const spawn: SpawnRunner = () => {
      launches++;
      if (launches === 1) throw new Error("No conversation found");
      return 1;
    };
    const again = await startTurn({ ...ctx, now: READY }, runId, {
      spawn, plannerEligible: () => true, sessionResumable: () => true,
    });
    expect(again).not.toBeNull();
    expect(again!.status).toBe("running");
    expect(claimedWakeups(ctx, again!.id)).toHaveLength(1);
    expect(readTask(ctx, again!.taskId!)!.brief.goal).toContain("planner handover");
    expect(again!.sessionId).not.toBe(turn.sessionId);
    expect(parseSpent(getRun(ctx, runId)!.spent).orchestratorTurns).toBe(2);
    expect(listDecisions(ctx, runId).some(d => /gone|No conversation/i.test(d.reason))).toBe(true);
    expect(launches).toBe(2);
  });

  test("a planner that cannot be given an id does not resume one it never created", async () => {
    const ctx = fakeCtx({ now: NOW });
    writePlanner(ctx, "codex");
    addDefinition(ctx, chain, "source");
    const run = insertRun(ctx, { workflow: "t/orch-chain", version: 1, repo: tmpDir(), brief: "secret brief" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#1", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const turn = await startTurn(ctx, run.id, { spawn: () => 1, plannerEligible: () => true });
    expect(turn!.sessionId).toBeUndefined();
    expect(getRun(ctx, run.id)!.sessionId).toBeUndefined();
    expect(readTask(ctx, turn!.taskId!)!.orchestratorSession).toBeUndefined();
    updateTask(ctx, turn!.taskId!, t => {
      t.run = {
        dir: tmpDir(), attempt: 1, executor: "codex", startedAt: NOW, mode: "current",
        workdir: tmpDir(), logFile: tmpDir(), agentSession: { id: "codex-sess-1", source: "header" },
      };
    });
    adoptDiscoveredPlannerSession(ctx, run.id, turn!.id, readTask(ctx, turn!.taskId!)!);
    expect(getRun(ctx, run.id)!.sessionId).toBe("codex-sess-1");
    await settleTurn(ctx, turn!.id, { outcome: "done" });
    addWakeup(workflowDatabase(ctx), {
      runId: run.id, cause: "step_failed", ref: "one#2", createdAt: NOW - COALESCE_WINDOW_S,
    });
    const again = await startTurn({ ...ctx, now: READY }, run.id, { spawn: () => 1, plannerEligible: () => true });
    expect(again!.sessionId).toBe("codex-sess-1");
    expect(readTask(ctx, again!.taskId!)!.orchestratorSession).toEqual({ id: "codex-sess-1", resume: true });
    expect(readTask(ctx, again!.taskId!)!.brief.goal).not.toContain("planner handover");
  });

  test("an ordinary execution abort does not retire a resumed session", () => {
    expect(resumeRejected("No conversation found with session ID")).toBe(true);
    expect(resumeRejected("could not resume")).toBe(true);
    expect(resumeRejected('{"subtype":"error_during_execution","is_error":true}')).toBe(false);
  });
});
