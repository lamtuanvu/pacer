import type { CliCase, GoldenReply } from "../../cli";

const tree = {
  nodes: [
    { taskId: "t-1", depth: 0, state: "running", title: "root", rev: 2 },
    { taskId: "t-child", depth: 1, state: "done", title: "child", model: "local/q", rev: 5 },
  ],
  totals: { tasks: 2, running: 1, queued: 0 },
};
const preview = {
  engine: { id: "core", version: "1.0.0" },
  validation: "ok",
  recommendedAction: "no-op",
  proposal: {
    state: "ranked",
    step: "s1",
    choices: [
      { id: "a", reason: "fast" },
      { id: "b", reason: "cheap" },
    ],
  },
  excluded: [{ id: "c", reason: "busy" }],
  uncertainty: ["low confidence"],
};
const op = (name: string, params: unknown, result: unknown): GoldenReply => ({
  op: name,
  params,
  result,
});
const treeLookup = op("dispatch.tree", { id: "t-1" }, tree);
const done = (result: unknown = { recorded: true }) => result;

/** The 19 dispatch verbs plus the exact usage and tree/preview text formats. */
export const cases: CliCase[] = [
  { name: "dispatch-usage", argv: ["dispatch"], home: "basic", service: "none" },
  {
    name: "dispatch-submit-usage",
    argv: ["dispatch", "submit", "--goal", "g"],
    home: "basic",
    service: "none",
  },
  {
    name: "dispatch-review-choose",
    argv: ["dispatch", "review", "--id", "x"],
    home: "basic",
    service: "none",
  },
  {
    name: "dispatch-tree-text",
    argv: ["dispatch", "tree", "--id", "t-1"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.tree", { id: "t-1" }, tree)],
  },
  {
    name: "dispatch-tree-json",
    argv: ["dispatch", "tree", "--id", "t-1", "--json"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.tree", { id: "t-1" }, tree)],
  },
  {
    name: "dispatch-preview-text",
    argv: ["dispatch", "preview", "--repo", "/repo", "--goal", "g"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.preview", { repo: "/repo", goal: "g", requirements: {} }, preview)],
  },
  {
    name: "dispatch-preview-json",
    argv: ["dispatch", "preview", "--repo", "/repo", "--goal", "g", "--json"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.preview", { repo: "/repo", goal: "g", requirements: {} }, preview)],
  },
  {
    name: "dispatch-submit",
    argv: ["dispatch", "submit", "--goal", "g", "--repo", "/repo"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.submit", { goal: "g", repo: "/repo", options: {} }, done({ task_id: "t-1" }))],
  },
  {
    name: "dispatch-child-grant",
    argv: ["dispatch", "child", "--goal", "g", "--request-id", "r"],
    env: { PACER_WORK_GRANT: "pwg_test" },
    home: "basic",
    service: "fake",
    replies: [
      {
        ...op("dispatch.child", { goal: "g", requestId: "r", options: {} }, { task_id: "t-child" }),
        auth: "Bearer pwg_test",
      },
    ],
  },
  {
    name: "dispatch-list",
    argv: ["dispatch", "list"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.list", {}, { nodes: [], totals: { tasks: 0, running: 0, queued: 0 } })],
  },
  {
    name: "dispatch-events",
    argv: ["dispatch", "events", "--id", "t-1"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.events", { id: "t-1", after: 0 }, { events: [] })],
  },
  {
    name: "dispatch-wait",
    argv: ["dispatch", "wait", "--id", "t-1"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.wait", { id: "t-1", timeout_s: 600 }, { task: { id: "t-1" } })],
  },
  {
    name: "dispatch-review",
    argv: ["dispatch", "review", "--id", "t-1", "--accept"],
    home: "basic",
    service: "fake",
    replies: [
      treeLookup,
      op("dispatch.review", { id: "t-1", accepted: true, expect_rev: 2 }, done()),
    ],
  },
  {
    name: "dispatch-retry",
    argv: ["dispatch", "retry", "--id", "t-1", "--request-id", "r"],
    home: "basic",
    service: "fake",
    replies: [
      treeLookup,
      op("dispatch.retry", { id: "t-1", requestId: "r", expect_rev: 2 }, done()),
    ],
  },
  {
    name: "dispatch-answer",
    argv: ["dispatch", "answer", "--id", "t-1", "--request-id", "r", "--text", "hello"],
    home: "basic",
    service: "fake",
    replies: [
      treeLookup,
      op("dispatch.answer", { id: "t-1", requestId: "r", expect_rev: 2, text: "hello" }, done()),
    ],
  },
  {
    name: "dispatch-stop",
    argv: ["dispatch", "stop", "--id", "t-1"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.stop", { id: "t-1" }, done())],
  },
  {
    name: "dispatch-dependencies",
    argv: [
      "dispatch", "dependencies", "--id", "t-1", "--expect-rev", "2", "--depends-on", "a,b",
    ],
    home: "basic",
    service: "fake",
    replies: [
      op("dispatch.dependencies", { id: "t-1", dependencies: ["a", "b"], expect_rev: 2 }, done()),
    ],
  },
  {
    name: "dispatch-waive",
    argv: [
      "dispatch", "waive", "--id", "t-1", "--expect-rev", "2", "--dependency", "a", "--reason", "why",
    ],
    home: "basic",
    service: "fake",
    replies: [
      op("dispatch.dependencies.waive", { id: "t-1", dependency: "a", reason: "why", expect_rev: 2 }, done()),
    ],
  },
  {
    name: "dispatch-models",
    argv: ["dispatch", "models"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.models", {}, { models: [] })],
  },
  {
    name: "dispatch-refresh",
    argv: ["dispatch", "refresh", "--executor", "codex"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.refresh", { runner: "codex", force: false }, done())],
  },
  {
    name: "dispatch-analytics",
    argv: ["dispatch", "analytics", "--repo", "/repo"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.analytics", { repo: "/repo" }, { learningRevision: 5 })],
  },
  {
    name: "dispatch-enforcement",
    argv: ["dispatch", "enforcement", "--repo", "/repo"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.enforcement", { repo: "/repo" }, done())],
  },
  {
    name: "dispatch-probe",
    argv: ["dispatch", "probe", "--repo", "/repo", "--executor", "codex"],
    home: "basic",
    service: "fake",
    replies: [op("dispatch.enforcement.probe", { repo: "/repo", runner: "codex" }, done())],
  },
  {
    name: "dispatch-learning-reset",
    argv: ["dispatch", "learning-reset", "--repo", "/repo"],
    home: "basic",
    service: "fake",
    replies: [
      op("dispatch.analytics", { repo: "/repo" }, { learningRevision: 5 }),
      {
        ...op("dispatch.learning.reset", { repo: "/repo", excluded: false, expect_rev: 5 }, done()),
      },
    ],
  },
  { name: "dispatch-bad-op", argv: ["dispatch", "nope"], home: "basic", service: "none" },
];
