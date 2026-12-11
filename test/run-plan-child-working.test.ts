// A plan (generate step) whose child run is building reads as running everywhere, and waits on the person only when a question or review is open.
import { expect, test } from "bun:test";
import type { RunDetail } from "../src/dashboard/screens/types";
import { stripSteps } from "../src/view-model/run-board";
import { runWaitsOn } from "../src/view-model/run-gate";
import { liveChildWork } from "../src/view-model/run-tree";
import { stripModel } from "../app/src/screens/canvas/run-strip-model";

const plan = { runId: "run_p", stepId: "plan", attempt: 1, status: "waiting", result: { childRunId: "gen/run_p/plan/a1/v1" }, startedAt: 1 };
const children = { "gen/run_p/plan/a1/v1": { steps: [{ stepId: "build", status: "running" }, { stepId: "spec", status: "done" }] } };
const idle = { "gen/run_p/plan/a1/v1": { steps: [{ stepId: "build", status: "done" }] } };
const detail = { run: { id: "run_p" }, steps: [plan], graphs: [] } as unknown as RunDetail;

test("liveChildWork names the child's running steps, and is null when nothing there runs or the step is not a waiting plan", () => {
  expect(liveChildWork(plan, children)).toEqual(["build"]);
  expect(liveChildWork(plan, idle)).toBeNull();
  expect(liveChildWork(plan, undefined)).toBeNull();
  expect(liveChildWork({ ...plan, status: "done" }, children)).toBeNull();
});

test("the Overview step reads running while the plan's child runs, and Waiting again once it does not", () => {
  expect(stripSteps(detail, [], children)[0]!.status).toBe("running");
  expect(stripSteps(detail, [], idle)[0]!.status).toBe("waiting");
  expect(stripSteps(detail, [])[0]!.status).toBe("waiting");
});

test("the run waits on executors while the plan's child works, and on you only for an open question or review", () => {
  const run = { id: "run_p", status: "waiting", waitsOn: "you" };
  expect(runWaitsOn(run, [], false, true)).toBe("executors");
  expect(runWaitsOn(run, [], true, true)).toBe("you");
  expect(runWaitsOn(run, [{ id: "run_review:t", kind: "review", run: { id: "run_p" }, gate: { kind: "step_review" } }], false, true)).toBe("review");
  expect(runWaitsOn(run, [], false, false)).toBe("you");
});

test("the canvas strip says Running with what runs for a plan whose child works", () => {
  const def = { entry: "plan", edges: [{ from: "plan", to: "done" }], steps: { plan: { type: "generate" }, done: { type: "end" } } };
  const m = stripModel({ steps: [plan], definition: def, questions: [], runStatus: "waiting", children: children as never });
  expect(m.chips[0]).toMatchObject({ state: "running", word: "Running", detail: "build" });
  expect(m.sentence).toBe("Step 1 of 1, Plan: running. Its steps now: build.");
  expect(stripModel({ steps: [plan], definition: def, questions: [], runStatus: "waiting" }).chips[0]!.state).toBe("waiting");
});
