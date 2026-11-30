import type { CliCase } from "../../cli";

/** Local validation and refusal paths for native task commands. */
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
    argv: ["review", "t-20270115-150000-88b9", "--accept", "--reject"],
    home: "tasks",
    service: "none",
  },
  {
    name: "review-retry-on-requires-executor",
    argv: ["review", "t-20270115-150000-88b9", "--retry-on"],
    home: "tasks",
    service: "none",
  },
  {
    name: "review-executor-send-back",
    argv: ["review", "t-20270115-150000-88b9", "--send-back"],
    env: { PACER_ROLE: "executor", PACER_TASK_ID: "t-20270115-150000-88b9" },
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
    argv: ["watch", "t-20270115-150000-88b9", "--timeout", "0"],
    home: "tasks",
    service: "none",
  },
];
