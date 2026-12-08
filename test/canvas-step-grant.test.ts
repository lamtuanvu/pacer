// A design step under strict work grants (pwg_ + pet_, as the engine launches every workflow step): the canvas
// commands the step prompts name reach the service with the step's own grant, inside its own worktree, and nothing
// else opens. The grant itself is unchanged: these are the canvas operations it already allowed (core/work.ts).
import { afterEach, expect, test } from "bun:test";
import { mkdirSync, realpathSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { main } from "../src/cli";
import { issueEnforcementToken } from "../src/dispatch/enforcement-token";
import { getWork, issueWorkGrant, registerWork } from "../src/dispatch/work";
import { startServer } from "../src/serve/http";
import { createTask, updateTask } from "../src/tasks/store";
import type { DelegateInput } from "../src/tasks/api";
import type { TaskRecord } from "../src/tasks/types";
import type { Ctx } from "../src/types";
import { startRun, type EngineDeps } from "../src/workflow/engine";
import type { WorkflowDef } from "../src/workflow/schema";
import { addDefinition, stepsOfRun } from "../src/workflow/store";
import { fakeCtx, tmpDir } from "./helpers";

const CLI_REFUSAL = "pacer: work grants only allow scoped dispatch commands";
const def: WorkflowDef = {
  id: "t/design-grant", version: 1, entry: "system",
  steps: { system: { type: "agent", kind: "docs", prompt: "Open the project", result: { required: ["project"] } }, done: { type: "end" } },
  edges: [{ from: "system", to: "done" }],
};

const servers: { stop: () => Promise<void> }[] = [];
afterEach(async () => { await Promise.all(servers.splice(0).map(s => s.stop())); });

/** One running step task of a real run, launched the way the engine launches it: strict, with a pwg_ and a pet_. */
async function stepWorker() {
  const ctx = fakeCtx({ now: Date.now() / 1000 });
  addDefinition(ctx, def, "source");
  const deps: EngineDeps = {
    delegate: async (c, input: DelegateInput): Promise<TaskRecord> => {
      const task = createTask(c, { brief: input.brief, kind: input.kind ?? null, requestedExecutor: null, timeoutS: 600, ...(input.requestId !== undefined ? { requestId: input.requestId } : {}) });
      if (input.workParent) registerWork(c, task.id, input.dispatch ?? {}, input.workParent, input.workGrant);
      return task;
    },
    stopTask: (c, id) => { updateTask(c, id, t => { t.state = "stopped"; }); },
  };
  const run = await startRun(ctx, { workflow: "t/design-grant", repo: tmpDir(), brief: "B" }, undefined, deps);
  const taskId = stepsOfRun(ctx, run.id).find(s => s.stepId === "system")!.taskId!;
  const worktree = realpathSync(tmpDir());
  updateTask(ctx, taskId, t => { t.state = "running"; t.worktree = worktree; });
  const server = startServer(() => ({ ...ctx, now: Date.now() / 1000 }), { port: 0, listener: false, pumpMs: 0 });
  servers.push(server);
  const worker: Ctx = { ...ctx, env: { ...ctx.env, PACER_ROLE: "executor", PACER_TASK_ID: taskId, PACER_PORT: String(server.port), PACER_ENFORCEMENT_MODE: "strict",
    PACER_WORK_GRANT: issueWorkGrant(ctx, taskId, 1), PACER_ENFORCEMENT_TOKEN: issueEnforcementToken(ctx, taskId, 1) } };
  return { ctx, worker, worktree, taskId };
}

const json = (out: string) => JSON.parse(out) as { project: { id: string } };

test("the engine launches a design step strict, with both credentials", async () => {
  const { ctx, taskId } = await stepWorker();
  expect(getWork(ctx, taskId)!.options).toMatchObject({ allowDelegation: true, delegationEnforcement: "strict" });
});

test("allowed: the system step creates its project in its worktree, and the variant commands work on it", async () => {
  const { worker, worktree } = await stepWorker();
  const folder = join(worktree, "design/sign-in");
  const created = await main(["canvas", "create", folder, "--name", "Sign in", "--json"], worker);
  expect(created.err).toBe("");
  expect(created.code).toBe(0);
  const id = json(created.out).project.id;
  expect(id).toMatch(/^cnv_/);
  writeFileSync(join(folder, "canvas.json"), JSON.stringify({ v: 1, name: "Sign in", boards: [{ id: "home-a", file: "home-a.html", title: "Home A", x: 0, y: 0, w: 400, h: 300, status: "draft" }] }));
  writeFileSync(join(folder, "home-a.html"), "<h1>a</h1>");
  for (const argv of [["boards", id], ["board", "get", id, "home-a"], ["board", "set", id, "home-a", "--title", "Home, variant A"], ["findings", id, "--board", "home-a"], ["open", folder]]) {
    const r = await main(["canvas", ...argv], worker);
    expect({ argv, err: r.err, code: r.code }).toEqual({ argv, err: "", code: 0 });
  }
  // On a resumed variant task: attach, read the open threads, detach; all under the step's own grant.
  const attached = await main(["canvas", "attach", id, "--json"], worker);
  expect(attached.err).toBe("");
  const lease = (JSON.parse(attached.out) as { attachment: { lease: string } }).attachment.lease;
  for (const argv of [["comments", id, "--state", "open", "--lease", lease], ["detach", id, "--lease", lease]]) {
    const r = await main(["canvas", ...argv], worker);
    expect({ argv, err: r.err, code: r.code }).toEqual({ argv, err: "", code: 0 });
  }
  // `pacer api call` reaches the same operations with the grant: the hello the grant transport refuses is not asked.
  const got = await main(["api", "call", "canvas.project.get", "--params", JSON.stringify({ id })], worker);
  expect(got.err).toBe("");
  expect(got.code).toBe(0);
});

test("refused: other projects, person-only canvas operations and everything outside the grant", async () => {
  const { ctx, worker, worktree } = await stepWorker();
  const folder = join(worktree, "design/x");
  const id = json((await main(["canvas", "create", folder, "--name", "X", "--json"], worker)).out).project.id;
  writeFileSync(join(folder, "canvas.json"), JSON.stringify({ v: 1, name: "X", boards: [{ id: "a", file: "a.html", title: "A", x: 0, y: 0, w: 400, h: 300, status: "draft" }] }));
  writeFileSync(join(folder, "a.html"), "<h1>a</h1>");
  // Another project of the person's, outside this step's worktree.
  const elsewhere = join(realpathSync(tmpDir()), "design/other");
  mkdirSync(elsewhere, { recursive: true });
  writeFileSync(join(elsewhere, "canvas.json"), JSON.stringify({ v: 1, name: "Other", boards: [] }));
  const other = (await callOp(ctx, "canvas.project.open", { path: elsewhere }, { participant: "human" }) as { project: { id: string } }).project.id;

  const refused = async (argv: string[], message: string | RegExp) => {
    const r = await main(argv, worker);
    expect({ argv, code: r.code === 0 ? 0 : "refused" }).toEqual({ argv, code: "refused" });
    expect(r.err).toMatch(message);
  };
  // Outside its worktree: neither a new project nor the person's other one.
  await refused(["canvas", "create", join(realpathSync(tmpDir()), "design/y"), "--name", "Y"], /limited to (paths inside )?your own worktree/);
  await refused(["canvas", "boards", other], /own worktree|not_allowed|unknown/);
  // The person's decisions on a board stay the person's.
  await refused(["canvas", "board", "set", id, "a", "--status", "approved"], /person/);
  await refused(["canvas", "board", "set", id, "a", "--status", "ready", "--override-findings"], /person|override/);
  // Commands with no operation in the grant stay refused before anything is sent.
  for (const argv of [["canvas", "list"], ["canvas", "enable", "design", "--yes"], ["canvas", "disable", "design"], ["canvas", "kinds"],
    ["canvas", "start", "design", "--brief", "x"], ["canvas", "close", id], ["canvas", "comment", id, "a", "hi"], ["canvas", "send", id],
    ["canvas", "board", "remove", id, "a"], ["canvas", "restore", id, "a", "0".repeat(64)], ["canvas", "export", id, "--out", worktree],
    ["canvas", "set", id, "--send-mode", "immediate"], ["canvas", "resolve", "thr_x"], ["canvas", "show", id], ["canvas"]]) {
    await refused(argv, CLI_REFUSAL);
  }
  // Through `pacer api call` the service refuses them too.
  for (const [op, params] of [["canvas.project.list", {}], ["canvas.kind.enable", { kind: "design" }], ["canvas.kind.start", { kind: "design", repo: worktree, brief: "x" }], ["canvas.project.close", { id }]] as const) {
    const r = await main(["api", "call", op, "--params", JSON.stringify(params)], worker);
    expect({ op, code: r.code === 0 ? 0 : "refused" }).toEqual({ op, code: "refused" });
  }
});
