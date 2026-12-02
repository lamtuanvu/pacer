import { describe, expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { main } from "../src/cli";
import { dispatchDatabase } from "../src/dispatch/store";
import { taskMessageEvents } from "../src/messaging/publish";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import { insertStep } from "../src/workflow/store";
import { fakeCtx, tmpDir } from "./helpers";

function writeStrategy(ctx: ReturnType<typeof fakeCtx>) {
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), [
    "planner: claude-code",
    "providers:",
    "  claude-code: {}",
    "  codex: {}",
    "execution:",
    "  local_max_tasks: 4",
    "",
  ].join("\n"));
}

function task(ctx: ReturnType<typeof fakeCtx>, goal: string, workflowStep = false) {
  return createTask(ctx, {
    brief: { goal, repo: tmpDir() },
    kind: "research",
    requestedExecutor: null,
    timeoutS: 60,
    ...(workflowStep ? { workflowStep: true } : {}),
  });
}

describe("run step tasks stay out of ordinary lists", () => {
  test("lists and counts omit them; id, needs-you, and capacity keep them", async () => {
    const ctx = fakeCtx();
    writeStrategy(ctx);
    const ordinaryRunning = task(ctx, "ordinary running");
    const ordinaryQueued = task(ctx, "ordinary queued");
    const marked = task(ctx, "marked step", true);
    const stepped = task(ctx, "step row only");
    const child = task(ctx, "delegated child");
    const retry = task(ctx, "step retry");
    const asking = task(ctx, "step question", true);
    const orchestrate = createTask(ctx, {
      brief: { goal: "orchestrate", repo: tmpDir() },
      kind: "orchestrate",
      requestedExecutor: null,
      timeoutS: 60,
    });
    const root = createTask(ctx, {
      brief: { goal: "workflow root", repo: tmpDir() },
      kind: "workflow-root",
      requestedExecutor: null,
      timeoutS: 60,
    });
    insertStep(ctx, { runId: "run_steplist", stepId: "one", attempt: 1, taskId: stepped.id, status: "running" });
    dispatchDatabase(ctx).query(
      "INSERT INTO work_nodes(task_id, parent_id, root_id, depth, options, dependencies) VALUES (?, ?, ?, 1, '{}', '[]')",
    ).run(child.id, marked.id, marked.id);
    updateTask(ctx, retry.id, t => { t.retryOf = marked.id; t.state = "done"; });
    updateTask(ctx, child.id, t => { t.state = "done"; });
    updateTask(ctx, asking.id, t => {
      t.state = "needs_input";
      t.question = { text: "Which name?", at: ctx.now };
    });
    updateTask(ctx, orchestrate.id, t => { t.state = "done"; });
    updateTask(ctx, root.id, t => { t.state = "done"; });

    const ids = (rows: { id?: string; task_id?: string }[]) => rows.map(row => row.id ?? row.task_id);
    const listed = await callOp(ctx, "task.list", { limit: 50 }) as { tasks: { id: string }[] };
    const listedIds = ids(listed.tasks);
    expect(listedIds).toContain(ordinaryRunning.id);
    expect(listedIds).toContain(ordinaryQueued.id);
    for (const hidden of [marked, stepped, child, retry, asking, orchestrate, root]) {
      expect(listedIds).not.toContain(hidden.id);
    }

    const opted = await callOp(ctx, "task.list", { limit: 50, include_run_steps: true }) as { tasks: { id: string }[] };
    const optedIds = ids(opted.tasks);
    for (const shown of [ordinaryRunning, ordinaryQueued, marked, stepped, child, retry, asking]) {
      expect(optedIds).toContain(shown.id);
    }
    expect(optedIds).not.toContain(orchestrate.id);
    expect(optedIds).not.toContain(root.id);

    const got = await callOp(ctx, "task.get", { id: marked.id }) as { id: string };
    expect(got.id).toBe(marked.id);
    const stopped = await callOp(ctx, "task.stop", { id: child.id, expect_rev: readTask(ctx, child.id)!.rev }) as { task_id: string };
    expect(stopped.task_id).toBe(child.id);

    const cli = await main(["tasks", "--json"], ctx);
    expect(cli.code).toBe(0);
    const cliIds = ids(JSON.parse(cli.out) as { task_id: string }[]);
    expect(cliIds).toContain(ordinaryQueued.id);
    expect(cliIds).not.toContain(marked.id);
    const cliSteps = await main(["tasks", "--json", "--include-run-steps"], ctx);
    expect(ids(JSON.parse(cliSteps.out) as { task_id: string }[])).toContain(marked.id);
    const cliOne = await main(["tasks", marked.id, "--json"], ctx);
    expect(cliOne.code).toBe(0);
    expect(JSON.parse(cliOne.out).task_id).toBe(marked.id);

    const messages = taskMessageEvents(ctx, marked.id);
    expect(messages.some(event => event.type === "task")).toBe(true);
    expect(messages.some(event => event.type === "entity")).toBe(true);

    updateTask(ctx, ordinaryRunning.id, t => { t.state = "running"; t.executor = "codex"; });
    updateTask(ctx, marked.id, t => { t.state = "running"; t.executor = "claude-code"; });
    const snap = await callOp(ctx, "snapshot.get", {}) as {
      snapshot: {
        tasks: { id: string; runStep?: boolean }[];
        counts: { running: number; queued: number };
        machine: { used: number };
        attention: { id: string }[];
      };
    };
    const snapIds = snap.snapshot.tasks.map(t => t.id);
    expect(snapIds).toContain(ordinaryRunning.id);
    expect(snapIds).toContain(ordinaryQueued.id);
    for (const shown of [marked, stepped, child, retry, asking]) {
      expect(snapIds).toContain(shown.id);
      expect(snap.snapshot.tasks.find(t => t.id === shown.id)?.runStep).toBe(true);
    }
    expect(snapIds).not.toContain(orchestrate.id);
    expect(snapIds).not.toContain(root.id);
    expect(snap.snapshot.counts.running).toBe(1);
    expect(snap.snapshot.counts.queued).toBe(1);
    expect(snap.snapshot.machine.used).toBe(2);
    expect(snap.snapshot.attention.some(item => item.id === `question:${asking.id}`)).toBe(true);
  });
});
