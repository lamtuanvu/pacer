// A human step's question can link to a canvas project: the id is resolved from a step result when the question is raised,
// stored with the question, shown by the question reads, and refused when it is not a canvas id. A question without a link is unchanged.
import { expect, test } from "bun:test";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { callOp, type OpDeps } from "../src/api/ops";
import type { DelegateInput } from "../src/tasks/api";
import { createTask, readTask, updateTask } from "../src/tasks/store";
import type { TaskRecord } from "../src/tasks/types";
import type { Ctx } from "../src/types";
import { onTaskSettled, recordStepResult, startRun, type EngineDeps } from "../src/workflow/engine";
import { parseWorkflow } from "../src/workflow/parse";
import { resolveTemplateText } from "../src/workflow/template";
import { answerQuestion } from "../src/workflow/questions";
import { addDefinition, getQuestion, getRun, listQuestions, stepsOfRun } from "../src/workflow/store";
import { validateWorkflow } from "../src/workflow/validate";
import { canvasHint, questionCmd } from "../src/commands/question";
import { runCmd } from "../src/commands/run";
import { fakeCtx, tmpDir } from "./helpers";

const source = (link: string | null) => `id: t/question-link
version: 1
steps:
  system: { type: agent, kind: docs, prompt: "make the project", result: { required: [project] } }
  review:
    type: human
    decision: must
    question:
      text: Approve these designs, or ask for a revise?
      kind: approve_revise
${link === null ? "" : `      link: { canvas: "${link}" }\n`}  done: { type: end }
edges:
  - [system, review]
  - [review, done, "result.answer == 'approve'"]
  - [review, system, "result.answer == 'revise'", { max_loops: 2 }]
`;

function setup(link: string | null) {
  const ctx = fakeCtx();
  mkdirSync(ctx.pacerHome, { recursive: true });
  writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
  const { def, errors } = parseWorkflow(source(link));
  expect(errors).toEqual([]);
  expect(validateWorkflow(def!)).toEqual([]);
  addDefinition(ctx, def!, "src");
  const delegate: EngineDeps["delegate"] = async (c, input: DelegateInput) => createTask(c, {
    brief: input.brief, kind: input.kind ?? null, requestedExecutor: null, timeoutS: 600,
    ...(input.title !== undefined ? { title: input.title } : {}), ...(input.requestId !== undefined ? { requestId: input.requestId } : {}),
  });
  const deps = { delegate, stopTask: (c: Ctx, id: string) => { updateTask(c, id, t => { t.state = "stopped"; }); } } satisfies EngineDeps;
  const opDeps: OpDeps = { delegate, spawnRunner: () => 1 };
  return { ctx, deps, opDeps };
}

async function reachReview(link: string | null, project: string) {
  const { ctx, deps, opDeps } = setup(link);
  const run = await startRun(ctx, { workflow: "t/question-link", repo: tmpDir(), brief: "a settings screen" }, undefined, deps);
  const system = stepsOfRun(ctx, run.id).find(s => s.stepId === "system")!;
  recordStepResult(ctx, system.taskId!, { project });
  updateTask(ctx, system.taskId!, t => { t.state = "done"; });
  await onTaskSettled(ctx, system.taskId!, undefined, deps).catch(() => undefined);
  return { ctx, deps, opDeps, runId: run.id };
}

test("a link resolved from a step result round-trips through the store, question.get, question.list and run.get", async () => {
  const { ctx, runId, opDeps } = await reachReview("{{steps.system.result.project}}", "cnv_ABC123");
  expect(getRun(ctx, runId)?.status).toBe("waiting");
  const [q] = listQuestions(ctx, runId, "open");
  expect(q).toMatchObject({ stepId: "review", askerKind: "human_step", link: { canvas: "cnv_ABC123" } });
  expect(getQuestion(ctx, q!.id)?.link).toEqual({ canvas: "cnv_ABC123" });
  expect((await callOp(ctx, "question.get", { id: q!.id }, opDeps) as { link?: unknown }).link).toEqual({ canvas: "cnv_ABC123" });
  const listed = await callOp(ctx, "question.list", { run: runId, status: "open" }, opDeps) as { id: string; link?: unknown }[];
  expect(listed.find(x => x.id === q!.id)?.link).toEqual({ canvas: "cnv_ABC123" });
  const got = await callOp(ctx, "run.get", { id: runId }, opDeps) as { questions?: { id: string; link?: unknown }[] };
  if (got.questions) expect(got.questions.find(x => x.id === q!.id)?.link).toEqual({ canvas: "cnv_ABC123" });
});

test("a literal id works, and a question without a link has no link key at all", async () => {
  const literal = await reachReview("cnv_LITERAL1", "ignored");
  expect(listQuestions(literal.ctx, literal.runId, "open")[0]?.link).toEqual({ canvas: "cnv_LITERAL1" });
  const plain = await reachReview(null, "cnv_ABC123");
  const [q] = listQuestions(plain.ctx, plain.runId, "open");
  expect(q).toBeDefined();
  expect(Object.keys(q!)).not.toContain("link");
  expect(JSON.stringify(await callOp(plain.ctx, "question.get", { id: q!.id }, plain.opDeps))).not.toContain("link");
});

test("a value that is not a canvas id fails the step start with a message naming the step", async () => {
  const { ctx, runId } = await reachReview("{{steps.system.result.project}}", "../../etc/passwd");
  expect(listQuestions(ctx, runId, "open")).toEqual([]);
  const run = getRun(ctx, runId)!;
  expect(run.status).toBe("failed");
  expect(run.reason ?? "").toContain("step 'review'");
  expect(run.reason ?? "").toContain("not a canvas project id");
});

test("a missing result field fails the same way, and a malformed link in a workflow file is refused", () => {
  const { errors } = parseWorkflow(source("x").replace('link: { canvas: "x" }', "link: { canvas: x, extra: 1 }"));
  expect(errors.map(e => e.message).join(" ")).toContain("unknown field 'extra'");
  expect(parseWorkflow(source("x").replace('link: { canvas: "x" }', "link: {}")).errors.length).toBeGreaterThan(0);
});

test("resolveTemplateText gives raw text for one expression and nothing for anything else", () => {
  const scope = { brief: "b", steps: { system: { result: { project: "cnv_X", n: 3 } } } };
  expect(resolveTemplateText("{{steps.system.result.project}}", scope)).toBe("cnv_X");
  expect(resolveTemplateText(" {{ steps.system.result.project }} ", scope)).toBe("cnv_X");
  expect(resolveTemplateText("cnv_literal", scope)).toBe("cnv_literal");
  expect(resolveTemplateText("{{steps.system.result.n}}", scope)).toBeUndefined();
  expect(resolveTemplateText("{{steps.nope.result.project}}", scope)).toBeUndefined();
  expect(resolveTemplateText("a {{brief}} b", scope)).toBeUndefined();
});

test("the CLI prints the canvas id and the show hint for a linked question, and nothing extra otherwise or with --json", async () => {
  const linked = await reachReview("{{steps.system.result.project}}", "cnv_ABC123");
  const [q] = listQuestions(linked.ctx, linked.runId, "open");
  const hint = "canvas cnv_ABC123  open it with: pacer canvas show cnv_ABC123";
  expect((await questionCmd(["get", q!.id], linked.ctx, linked.opDeps)).out).toContain(hint);
  expect((await questionCmd(["list", "--run", linked.runId], linked.ctx, linked.opDeps)).out).toContain(`${q!.id}: ${hint}`);
  expect((await questionCmd(["get", q!.id, "--json"], linked.ctx, linked.opDeps)).out).not.toContain("open it with");
  expect((await runCmd(["show", linked.runId], linked.ctx, linked.opDeps)).out).toContain(`  ${hint}`);
  const plain = await reachReview(null, "cnv_ABC123");
  const [p] = listQuestions(plain.ctx, plain.runId, "open");
  expect((await questionCmd(["get", p!.id], plain.ctx, plain.opDeps)).out).not.toContain("canvas");
  expect(canvasHint({ link: { canvas: "cnv_x\u001b[31m" } })).toBeNull();
  expect(canvasHint({})).toBeNull();
});

test("the last-round note fits the question kind: revise and approve for approve_revise, neutral for others", async () => {
  for (const [kind, extra, expected] of [
    ["approve_revise", "", "another revise is not allowed"],
    ["single", ", options: [again, stop]", "taking the loop again would end the run as failed"],
  ] as const) {
    const ctx = fakeCtx();
    mkdirSync(ctx.pacerHome, { recursive: true });
    writeFileSync(join(ctx.pacerHome, "strategy.yaml"), "planner: claude-code\nproviders: {claude-code: {}, codex: {}}\n");
    const go = kind === "single" ? "again" : "revise";
    const text = `id: t/last-${kind}
version: 1
steps:
  ask: { type: human, decision: must, question: { text: "Next?", kind: ${kind}${extra} } }
  done: { type: end }
edges:
  - [ask, ask, "result.answer == '${go}'", { max_loops: 1 }]
  - [ask, done, "result.answer != '${go}'"]
`;
    const { def, errors } = parseWorkflow(text);
    expect(errors).toEqual([]);
    addDefinition(ctx, def!, "src");
    const delegate: EngineDeps["delegate"] = async c => createTask(c, { brief: { goal: "x", repo: ctx.home }, kind: null, requestedExecutor: null, timeoutS: 60 });
    const deps = { delegate, stopTask: () => {} } satisfies EngineDeps;
    const run = await startRun(ctx, { workflow: `t/last-${kind}`, repo: tmpDir(), brief: "b" }, undefined, deps);
    const first = listQuestions(ctx, run.id, "open")[0]!;
    expect(first.text).not.toContain("last round");
    await answerQuestion(ctx, { id: first.id, answer: go, ...(kind === "approve_revise" ? { note: "n" } : {}), expectRev: first.rev }, { spawnRunner: () => 1, engineDeps: deps });
    const last = listQuestions(ctx, run.id, "open")[0]!;
    expect(last.text).toContain("This is the last round");
    expect(last.text).toContain(expected);
    if (kind === "single") expect(last.text).not.toContain("Approve to finish");
  }
});
