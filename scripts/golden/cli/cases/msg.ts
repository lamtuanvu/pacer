import type { CliCase } from "../../cli";

/**
 * B10-5 message commands: msg (send/inbox) and tree turn state. These run
 * in-process against the local message store and task store, so the fake
 * service is configured but the op results are computed from the copied home
 * (declared via `ops`) to keep the recorded stdout and replies consistent.
 */
export const cases: CliCase[] = [
  { name: "msg-usage", argv: ["msg"], home: "tasks", service: "none" },
  { name: "msg-nope", argv: ["msg", "bogus"], home: "tasks", service: "none" },
  { name: "msg-send-arity", argv: ["msg", "send"], home: "tasks", service: "none" },
  { name: "msg-hook-usage", argv: ["msg", "hook"], home: "tasks", service: "none" },
  { name: "tree-usage", argv: ["tree"], home: "tasks", service: "none" },
  { name: "tree-json", argv: ["tree", "x", "--json", "--extra"], home: "tasks", service: "none" },

  {
    name: "msg-send",
    argv: ["msg", "send", "t-20261130-091103-abcd", "hi"],
    home: "tasks",
    service: "fake",
    ops: [["msg.send", { to: "task:t-20261130-091103-abcd", body: "hi", kind: "message" }]],
  },
  {
    // `--wait` NO_REPLY short-circuit: a done task with no session returns
    // delivery `no_session`, so the CLI must not block on msg.wait.
    // (Sending `--to human` yields `pull`, which does wait for a reply.)
    name: "msg-send-wait-no-reply",
    argv: ["msg", "send", "t-20261130-091103-0001", "hi", "--wait"],
    home: "tasks",
    service: "fake",
    env: { CLAUDECODE: "1" },
    seedFiles: {
      "tasks/t-20261130-091103-0001.json": JSON.stringify({
        rev: 1,
        id: "t-20261130-091103-0001",
        createdAt: 1_800_000_000,
        brief: { goal: "g", repo: ".", scope: "cli" },
        kind: "feature",
        requestedExecutor: "codex",
        timeoutS: 600,
        title: "ns",
        state: "done",
        origin: "external:claude-code",
        attempts: [],
        executor: "codex",
      }),
    },
    ops: [["msg.send", { to: "task:t-20261130-091103-0001", body: "hi", kind: "message" }]],
    normalize: [
      [String.raw`m-\d{14}-[0-9a-f]+`, "m-MESSAGE"],
      [String.raw`"createdAt":\s*[\d.]+`, '"createdAt": TIME'],
    ],
    // Applied to the whole reply JSON; replacements must stay valid JSON.
    normalizeParams: [
      [String.raw`m-\d{14}-[0-9a-f]+`, "m-MESSAGE"],
      [String.raw`"createdAt":\s*[\d.]+`, '"createdAt":"TIME"'],
    ],
  },
  {
    name: "msg-inbox",
    argv: ["msg", "inbox"],
    home: "tasks",
    service: "fake",
    ops: [["msg.inbox", { unread_only: true }]],
  },
  {
    name: "msg-inbox-all-json",
    argv: ["msg", "inbox", "--all", "--json"],
    home: "tasks",
    service: "fake",
    ops: [["msg.inbox", { unread_only: false }]],
  },
  {
    name: "msg-log",
    argv: ["msg", "log", "t-20261130-091103-abcd"],
    home: "tasks",
    service: "fake",
    ops: [["msg.log", { task: "t-20261130-091103-abcd" }]],
  },
  {
    name: "msg-read",
    argv: ["msg", "read", "m1", "m2"],
    home: "tasks",
    service: "fake",
    ops: [["msg.read", { ids: ["m1", "m2"] }]],
  },
  {
    name: "msg-confirm",
    argv: ["msg", "confirm", "m1"],
    home: "tasks",
    service: "fake",
    ops: [["msg.confirm", { id: "m1" }]],
  },
  {
    name: "msg-close",
    argv: ["msg", "close", "t-20261130-091103-abcd"],
    home: "tasks",
    service: "fake",
    ops: [["msg.close", { task: "t-20261130-091103-abcd" }]],
  },
  {
    name: "msg-policy",
    argv: ["msg", "policy"],
    home: "tasks",
    service: "fake",
    ops: [["msg.policy", {}]],
  },
  {
    name: "msg-policy-remove",
    argv: ["msg", "policy", "--project", "r", "--remove"],
    home: "tasks",
    service: "fake",
  },
  {
    name: "msg-hook-stop-codex",
    argv: ["msg", "hook", "stop", "--planner", "codex"],
    home: "empty",
    service: "none",
    stdin: JSON.stringify({ session_id: "sess-1", cwd: "/repo" }),
  },
  {
    name: "tree-status",
    argv: ["tree", "t-20261130-091103-abcd"],
    home: "tasks",
    service: "fake",
    ops: [["tree.status", { task: "t-20261130-091103-abcd" }]],
  },
];