import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import type { CliCase } from "../../cli";

const homeDir = resolve(import.meta.dir, "../../../../crates/cli/tests/golden/homes/tasks");
const seed = JSON.parse(readFileSync(resolve(homeDir, "ids.json"), "utf8")) as {
  ids: Record<string, string>;
};
const ids = seed.ids;
const record = (role: string) =>
  JSON.parse(readFileSync(join(homeDir, "tasks", `${ids[role]}.json`), "utf8"));
/** Stable placeholders for the per-seed random task ids. */
const normalize: [string, string][] = Object.entries(ids).map(([role, id]) => [id, `<${role}>`]);

/** Local validation and happy paths for native task commands. */
export const cases: CliCase[] = [
  { name: "tasks-restore-usage", argv: ["tasks", "restore"], home: "tasks", service: "none" },
  { name: "tasks-prune-extra", argv: ["tasks", "prune", "extra"], home: "tasks", service: "none" },
  { name: "wait-usage", argv: ["wait"], home: "tasks", service: "none" },
  { name: "review-usage", argv: ["review"], home: "tasks", service: "none" },
  { name: "dismiss-usage", argv: ["dismiss"], home: "tasks", service: "none" },
  { name: "retry-usage", argv: ["retry"], home: "tasks", service: "none" },
  { name: "stop-usage", argv: ["stop"], home: "tasks", service: "none" },
  {
    name: "review-two-verdicts",
    argv: ["review", ids.done, "--accept", "--reject"],
    home: "tasks",
    service: "none",
  },
  {
    name: "review-retry-on-requires-executor",
    argv: ["review", ids.done, "--retry-on"],
    home: "tasks",
    service: "none",
  },
  {
    name: "review-executor-send-back",
    argv: ["review", ids.done, "--send-back"],
    env: { PACER_ROLE: "executor", PACER_TASK_ID: ids.done },
    home: "tasks",
    service: "none",
  },
  { name: "answer-arity", argv: ["answer", "a", "b", "c"], home: "tasks", service: "none" },
  { name: "answer-bad-option", argv: ["answer", "--bogus", "a", "b"], home: "tasks", service: "none" },
  { name: "send-arity", argv: ["send", "a"], home: "tasks", service: "none" },
  { name: "use-usage", argv: ["use"], home: "tasks", service: "none" },
  { name: "task-nope", argv: ["task", "nope"], home: "tasks", service: "none" },
  { name: "watch-usage", argv: ["watch"], home: "tasks", service: "none" },
  {
    name: "watch-timeout-zero",
    argv: ["watch", ids.done, "--timeout", "0"],
    home: "tasks",
    service: "none",
  },

  // Reads through the seeded task records.
  {
    name: "tasks-one",
    argv: ["tasks", ids.done],
    home: "tasks",
    service: "fake",
    normalize,
    replies: [{ op: "task.get", params: { id: ids.done }, result: record("done") }],
  },
  {
    name: "tasks-one-json",
    argv: ["tasks", ids.done, "--json"],
    home: "tasks",
    service: "fake",
    normalize,
    replies: [{ op: "task.get", params: { id: ids.done }, result: record("done") }],
  },
  {
    name: "tasks-list",
    argv: ["tasks"],
    home: "tasks",
    service: "fake",
    normalize,
    replies: [{
      op: "task.list",
      params: { all: false },
      result: [
        { ...record("running"), state: "failed" },
        record("reviewed"),
        record("failed"),
        record("done"),
        record("queued"),
        record("needs_input"),
      ],
    }],
  },
  {
    name: "wait-done",
    argv: ["wait", ids.done],
    home: "tasks",
    service: "fake",
    normalize,
    replies: [{ op: "task.wait", params: { id: ids.done, timeout_s: 600 }, result: record("done") }],
  },

  // Happy paths. Declared replies carry the exact op result the native renderer
  // consumes; the TypeScript CLI records its reference output from the same home.
  {
    name: "tasks-prune-dry-run",
    argv: ["tasks", "prune", "--dry-run"],
    home: "tasks",
    service: "fake",
    normalize,
    replies: [{
      op: "task.prune",
      params: { dry_run: true },
      result: { tasks: [], dryRun: true, bytesSaved: 0, workingSetBytes: 0 },
    }],
  },
  {
    name: "tasks-restore",
    argv: ["tasks", "restore", ids.archived],
    home: "tasks",
    service: "fake",
    normalize,
    replies: [{
      op: "task.restore",
      params: { id: ids.archived },
      result: { task_id: ids.archived, state: "done" },
    }],
  },
  {
    name: "review-accept",
    argv: ["review", ids.done, "--accept"],
    home: "tasks",
    service: "fake",
    normalize,
    replies: [{
      op: "task.review",
      params: { id: ids.done, verdict: "accept" },
      result: { recorded: true },
    }],
  },
  {
    name: "send",
    argv: ["send", ids.running, "hi"],
    home: "tasks",
    service: "fake",
    normalize,
    replies: [{
      op: "task.send",
      params: { id: ids.running, text: "hi", force: false },
      error: { code: "unavailable", message: "the local backend cannot deliver live input" },
      status: 503,
    }],
  },
  {
    name: "clean-dry-run",
    argv: ["clean", "--dry-run"],
    home: "tasks",
    service: "fake",
    replies: [{
      op: "task.clean",
      params: { dry_run: true, force: false },
      result: { removed: [], kept: [] },
    }],
  },
  {
    name: "report-limit",
    argv: ["report-limit", "claude-code", "--until", "1800000000"],
    home: "tasks",
    service: "fake",
    replies: [{
      op: "limits.report",
      params: { provider: "claude-code", until: 1800000000 },
      result: { provider: "claude-code", account: "claude-code", exhaustedUntil: 1800000000 },
    }],
  },
  {
    name: "use",
    argv: ["use", "default"],
    home: "tasks",
    service: "fake",
    normalize: [[String.raw`/.*/ts-home/strategy\.yaml`, "/HOME/strategy.yaml"]],
    replies: [{
      op: "strategy.use",
      params: { name: "default" },
      result: { name: "default", path: "/HOME/strategy.yaml" },
    }],
  },
  {
    name: "dismiss-mixed",
    argv: ["dismiss", ids.done, "t-unknown"],
    home: "tasks",
    service: "fake",
    normalize,
    replies: [{
      op: "task.dismiss",
      params: { ids: [ids.done, "t-unknown"] },
      result: { dismissed: [{ id: ids.done }], unknown: ["t-unknown"] },
    }],
  },
  {
    name: "task-request-review",
    argv: ["task", "request-review", ids.done, "--note", "n"],
    home: "tasks",
    service: "fake",
    normalize,
    replies: [{
      op: "task.request_review",
      params: { id: ids.done, note: "n" },
      result: { task: { id: ids.done } },
    }],
  },
  {
    name: "retry",
    argv: ["retry", ids.failed],
    home: "tasks",
    service: "fake",
    normalize,
    replies: [{
      op: "task.retry",
      params: { id: ids.failed },
      error: { code: "invalid_input", message: "repo must be an absolute path or a registered repo key" },
      status: 400,
    }],
  },
  {
    name: "stop",
    argv: ["stop", ids.running],
    home: "tasks",
    service: "fake",
    normalize,
    replies: [{
      op: "task.stop",
      params: { id: ids.running },
      result: { id: ids.running, state: "stopped" },
    }],
  },
];
