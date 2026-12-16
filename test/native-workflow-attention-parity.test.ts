// Workflow-run attention on the Rust front door: while a run is live,
// `snapshot.get` and dismiss/snooze of its items answer as forwarded TypeScript
// does, over stdio and HTTP; questions keep their native path.
import { expect, test } from "bun:test";
import { cpSync, readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { childEnv, closedPort, fakeServiceManager } from "./child-env";
import { fakeCtx, tmpDir } from "./helpers";
import { spawnPinned } from "./port-isolation";
import { onTaskSettled, startRun, type EngineDeps } from "../src/workflow/engine";
import { deriveWorkflowAttention } from "../src/workflow/attention";
import { addDefinition, getRun, recordDecision, stepsOfRun, updateRun, workflowDatabase } from "../src/workflow/store";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import type { WorkflowDef } from "../src/workflow/schema";
import { REVIEW_GATE_STAYS } from "../src/view-model/run-gate";
import type { Ctx } from "../src/types";
import { coreReady } from "./core-ready";

const front = process.env.PACER_TEST_NATIVE_FRONT_DOOR;
const core = JSON.stringify([process.execPath, join(import.meta.dir, "../src/cli.ts")]);
const ALL = "snapshot.get,attention.snooze,attention.dismiss";
const WORKFLOW = /^(question:q_|run_review:|budget_|orchestrator_failed:|step_failed:|unresolved_wake:|publish_hold:|missing_tool:)/;

/** Live runs with person questions, planner/budget items, and a real publish_hold. */
async function fixture(): Promise<{ ctx: Ctx; ids: string[]; runs: string[] }> {
  const ctx = fakeCtx({ now: Math.floor(Date.now() / 1000) - 60, which: () => null });
  mkdirSync(join(ctx.pacerHome, "state"), { recursive: true, mode: 0o700 });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders:\n  codex: {}\n");
  const def: WorkflowDef = {
    id: "n/ask", version: 1, entry: "sign",
    steps: { sign: { type: "human", question: { text: "Sign?", kind: "approve_revise" } }, done: { type: "end" } },
    edges: [{ from: "sign", to: "done" }],
  };
  const router: WorkflowDef = {
    id: "n/router", version: 1, entry: "pick",
    steps: { pick: { type: "choose_workflow" }, done: { type: "end" } },
    edges: [{ from: "pick", to: "done" }],
  };
  const leaf: WorkflowDef = {
    id: "n/leaf", version: 1, entry: "gate",
    steps: {
      gate: { type: "human", decision: "must", approves: "publish", question: { text: "Ship?", kind: "approve_revise" } },
      done: { type: "end" },
    },
    edges: [{ from: "gate", to: "done", when: "result.answer == 'approve'" }],
  };
  addDefinition(ctx, def, JSON.stringify(def), { prompts: {} });
  addDefinition(ctx, router, JSON.stringify(router), { prompts: {} });
  addDefinition(ctx, leaf, JSON.stringify(leaf), { prompts: {} });
  const deps: EngineDeps = { delegate: async () => { throw new Error("no agent step"); }, stopTask: () => {} };
  const runs: string[] = [];
  for (let i = 0; i < 3; i++) runs.push((await startRun(ctx, { workflow: def.id, repo: ctx.home, brief: "b" }, undefined, deps)).id);
  updateRun(ctx, runs[1]!, getRun(ctx, runs[1]!)!.rev, { orchestratorState: "blocked", reason: "three failures" });
  updateRun(ctx, runs[2]!, getRun(ctx, runs[2]!)!.rev, { spent: JSON.stringify({ orchestrator_turns: 9999, message_turns: 0 }) });
  // The first run's question is one the publishing backstop opened: both sides add Stop run.
  workflowDatabase(ctx).query(`UPDATE workflow_steps SET "trigger" = ? WHERE run_id = ?`)
    .run(`publish-hold:${runs[0]}/sign#1`, runs[0]!);
  // A choose whose approved child failed to publish raises publish_hold: (S1).
  // Seed the approval decision directly — answerHumanStep needs a run branch tip.
  const { chooseWorkflow, failRun } = await import("../src/workflow/engine");
  const root = await startRun(ctx, { workflow: router.id, repo: ctx.home, brief: "hold" }, undefined, deps);
  runs.push(root.id);
  const child = await chooseWorkflow(ctx, { runId: root.id, stepId: "pick", workflow: leaf.id, reason: "a" }, undefined, deps);
  recordDecision(ctx, {
    runId: child.id, stepId: "gate", attempt: 1, actor: "person",
    kind: "publish_approved", choice: "approve", reason: `tip=${"a".repeat(40)}`,
  });
  await failRun(ctx, child.id, "publishing loop exhausted", undefined, deps);
  // Pause the hold root so a live HTTP service cannot start a planner turn between
  // the twin snapshot reads (expect_rev would otherwise drift).
  updateRun(ctx, root.id, getRun(ctx, root.id)!.rev, { pausedReason: "person" });
  // A real missing-tool step, not only a prefix in the filter. Paused and already
  // failed so a live service does not launch it or start a planner turn.
  const needs: WorkflowDef = {
    id: "n/needs", version: 1, entry: "check",
    steps: {
      check: { type: "agent", kind: "research", prompt: "Look", needs: ["desktop"] },
      done: { type: "end" },
    },
    edges: [{ from: "check", to: "done" }],
  };
  addDefinition(ctx, needs, JSON.stringify(needs), { prompts: {} });
  const needsDeps: EngineDeps = {
    delegate: async (ctx, input) => {
      const task = createTask(ctx, {
        brief: input.brief, kind: input.kind ?? null, requestedExecutor: null, timeoutS: 600,
        ...(input.title !== undefined ? { title: input.title } : {}),
      });
      if (input.toolRoute) updateTask(ctx, task.id, t => { t.toolRoute = input.toolRoute; });
      return readTask(ctx, task.id)!;
    },
    stopTask: () => {},
  };
  const missingRun = await startRun(ctx, { workflow: needs.id, repo: ctx.home, brief: "needs" }, undefined, needsDeps);
  runs.push(missingRun.id);
  const missingStep = stepsOfRun(ctx, missingRun.id)[0]!;
  updateTask(ctx, missingStep.taskId!, t => { t.state = "failed"; });
  await onTaskSettled(ctx, missingStep.taskId!, undefined, needsDeps);
  updateRun(ctx, missingRun.id, getRun(ctx, missingRun.id)!.rev, { pausedReason: "person" });
  const derived = deriveWorkflowAttention(ctx).map(item => item.id);
  const pick = (prefix: string) => {
    const id = derived.find(candidate => candidate.startsWith(prefix));
    if (!id) throw new Error(`fixture raises no ${prefix} item: ${derived}`);
    return id;
  };
  const questions = derived.filter(id => id.startsWith("question:q_"));
  // The router root and the missing-tool run do not raise a person question.
  if (questions.length < runs.length - 2) throw new Error(`fixture raises ${questions.length} questions: ${derived}`);
  return {
    ctx,
    ids: [pick("orchestrator_failed:"), pick("budget_spent:"), pick("publish_hold:"), pick("missing_tool:"), ...questions.filter(id => !id.includes(root.id))],
    runs,
  };
}

function twin(ctx: Ctx) {
  const home = tmpDir();
  cpSync(ctx.home, home, { recursive: true });
  return home;
}

function env(home: string, forward: string, port?: number) {
  return {
    ...childEnv(home, port),
    PATH: `${join(process.env.HOME!, "bin")}:${fakeServiceManager(home)}:/usr/bin:/bin`,
    PACER_CORE_ARGV: core, PACER_NO_UPDATE_CHECK: "1", PACER_NO_SELF_REPAIR: "1", PACER_DISCOVERY: "off",
    PACER_DEBUG_NATIVE: "1", PACER_LOGIN_ENV: "off",
    ...(forward ? { PACER_FORWARD_OPS: forward } : {}),
  };
}

type Call = { method: string; params: Record<string, unknown> };
const unknown = "run_review:t-missing";
const calls = (ids: string[]): Call[] => [
  { method: "snapshot.get", params: {} },
  ...[...ids, unknown].map(id => ({ method: "attention.snooze", params: { id, for: "1h" } })),
  { method: "snapshot.get", params: {} },
  ...[...ids, unknown].map(id => ({ method: "attention.dismiss", params: { id } })),
  { method: "snapshot.get", params: {} },
];

/** What the twin homes must agree on; clocks differ between the two runs. */
function outcome(method: string, reply: { result?: any; error?: any }) {
  if (method !== "snapshot.get") {
    return { method, error: reply.error?.message, done: reply.result?.dismissed ?? typeof reply.result?.until };
  }
  const items = (reply.result?.snapshot?.attention ?? []).filter((item: { id: string }) => WORKFLOW.test(item.id));
  return {
    method, error: reply.error?.message,
    items: items.map((item: any) => ({ id: item.id, kind: item.kind, title: item.title, severity: item.severity, actions: item.actions }))
      .sort((a: { id: string }, b: { id: string }) => a.id.localeCompare(b.id)),
  };
}

function hidden(home: string) {
  const store = JSON.parse(readFileSync(join(home, ".pacer", "state", "attention.json"), "utf8")) as Record<string, any>;
  return Object.fromEntries(Object.entries(store).filter(([id]) => WORKFLOW.test(id)).sort(([a], [b]) => a.localeCompare(b))
    .map(([id, entry]) => [id, { snoozed: entry.snoozedUntil !== undefined, dismissed: entry.dismissedSince !== undefined && entry.dismissedSince === entry.since }]));
}

/** Ops the front door answered itself, as `<op> <request number>` or `<op>`. */
const nativeOps = (stderr: string) => stderr.split("\n").filter(line => /^native (snapshot\.get|attention\.)/.test(line)).map(line => line.slice("native ".length));

async function stdio(home: string, forward: string, requests: Call[]) {
  const child = spawnPinned([front!, "api", "--stdio"], { env: env(home, forward), stdin: "pipe", stdout: "pipe", stderr: "pipe" });
  const stderr = new Response(child.stderr).text();
  const reader = child.stdout.getReader();
  let buffered = "";
  // Lockstep: a forwarded write must land before the next native read.
  const exchange = async (id: number, method: string, params: unknown) => {
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    child.stdin.flush();
    for (;;) {
      const at = buffered.indexOf("\n");
      if (at >= 0) {
        const line = JSON.parse(buffered.slice(0, at));
        buffered = buffered.slice(at + 1);
        if (line.id === id) return line;
        continue;
      }
      const { value, done } = await reader.read();
      if (done) throw new Error(`stdio closed: ${await stderr}`);
      buffered += new TextDecoder().decode(value);
    }
  };
  try {
    await exchange(1, "hello", { protocol: 3 });
    const replies = [];
    for (const [i, call] of requests.entries()) replies.push(outcome(call.method, await exchange(i + 2, call.method, call.params)));
    child.stdin.end();
    await child.exited;
    return { replies, native: nativeOps(await stderr) };
  } finally {
    if (child.exitCode === null) { child.kill("SIGTERM"); await child.exited; }
  }
}

async function http(home: string, forward: string, requests: Call[]) {
  const port = closedPort();
  const child = spawnPinned([front!, "serve", "--port", String(port)], { env: env(home, forward, port), stdin: "ignore", stdout: "ignore", stderr: "pipe" });
  const stderr = new Response(child.stderr).text();
  const base = `http://127.0.0.1:${port}`;
  try {
    let token = "";
    for (let i = 0; ; i++) {
      try {
        token = readFileSync(join(home, ".pacer", "token"), "utf8").trim();
        if (await coreReady(base, token, 2000)) break;
      } catch { /* not listening yet */ }
      if (child.exitCode !== null || i > 600) throw new Error(`service did not start: ${await stderr}`);
      await Bun.sleep(100);
    }
    const replies = [];
    const post = async (call: Call) => await (await fetch(`${base}/v3/ops/${call.method}`, {
      method: "POST", headers: { Authorization: `Bearer ${token}` }, body: JSON.stringify(call.params), signal: AbortSignal.timeout(60_000),
    })).json() as { result?: any; error?: any };
    for (const call of requests) {
      let reply = await post(call);
      // The running service writes the store; the core asks callers to retry a lost read race.
      for (let i = 0; i < 10 && reply.error?.message.startsWith("Session reservations changed"); i++) {
        await Bun.sleep(200);
        reply = await post(call);
      }
      replies.push(outcome(call.method, reply));
    }
    child.kill("SIGTERM");
    await child.exited;
    return { replies, native: nativeOps(await stderr) };
  } finally {
    if (child.exitCode === null) { child.kill("SIGKILL"); await child.exited; }
  }
}

test("the parity fixture raises the missing_tool item its ids snooze and dismiss", async () => {
  const { ctx, ids } = await fixture();
  const derived = deriveWorkflowAttention(ctx).map(item => item.id).filter(id => WORKFLOW.test(id));
  expect(ids.some(id => id.startsWith("missing_tool:"))).toBe(true);
  expect([...ids].sort()).toEqual([...derived].sort());
});

// SKIPPED until the S6 workflow port. Workflow attention is owned by the TypeScript core while it is on (S1-X2, S1-X3:
// the snapshot forwards while a workflow run is live and the workflow items' snooze and dismiss forward), so the
// native door no longer prints the `attention.snooze` markers this comparison counts; the core-off native handling of
// the same items is covered by crates/acceptance/tests/attention.rs. Un-skip and re-derive the expectations when S6
// moves workflow runs and their attention items into the native service.
for (const [transport, run] of [["stdio", stdio], ["HTTP", http]] as const) {
  test.skip(`workflow snapshot, snooze and dismiss match forced forwarding over ${transport} (skipped until the S6 workflow port)`, async () => {
    const { ctx, ids } = await fixture();
    const nativeHome = twin(ctx), forwardHome = twin(ctx);
    const requests = calls(ids);
    const native = await run(nativeHome, "", requests);
    // HTTP previously raced when a planner turn landed between reads; with the
    // hold root paused, an 8s gap on one twin must still match.
    if (transport === "HTTP") await Bun.sleep(8_000);
    const forwarded = await run(forwardHome, ALL, requests);
    expect(forwarded.native).toEqual([]);
    expect(native.replies).toEqual(forwarded.replies);
    const stops = (native.replies[0] as { items: { id: string; actions: { label: string }[] }[] }).items
      .filter(item => item.id.startsWith("question:") && item.actions.some(action => action.label === "Stop run"));
    expect(stops).toHaveLength(1);
    // The items are listed, then hidden by the snooze, and stay hidden.
    const snapshots = native.replies.filter(reply => reply.method === "snapshot.get") as { items: { id: string }[] }[];
    expect(snapshots.map(s => s.items.map(item => item.id))).toEqual([[...ids].sort(), [], []]);
    expect(native.replies.filter(reply => reply.method !== "snapshot.get").map(reply => reply.error)).toEqual(
      // An unknown review gate is refused as a gate, before the item is looked up.
      ["snooze", "dismiss"].flatMap(() => [...ids.map(() => undefined), REVIEW_GATE_STAYS]),
    );
    expect(hidden(nativeHome)).toEqual(hidden(forwardHome));
    expect(hidden(nativeHome)).toEqual(Object.fromEntries([...ids].sort().map(id => [id, { snoozed: true, dismissed: true }])));
    // Only question snoozes stay native (their dismiss is a task-item kind, forwarded already).
    expect(native.native.map(line => line.split(" ")[0])).toEqual(["attention.snooze", "attention.snooze", "attention.snooze"]);
  }, 180_000);
}

test.skipIf(!front)("snapshot.get is native again once no workflow run is live", async () => {
  const { ctx, runs } = await fixture();
  for (const id of runs) updateRun(ctx, id, getRun(ctx, id)!.rev, { status: "stopped" });
  const home = twin(ctx);
  const { replies, native } = await stdio(home, "", [{ method: "snapshot.get", params: {} }]);
  expect(replies).toEqual([{ method: "snapshot.get", error: undefined, items: [] }]);
  expect(native).toEqual(["snapshot.get 2"]);
}, 120_000);
