import type { CliCase } from "../../cli";

const task = "t-20260115-180000-0ab1";
const missing = "t-20260115-180000-cafe";

/**
 * Message and tree commands (B10-5).
 *
 * TS's `msg` and `tree` run every op in-process via `callOp` against the seeded
 * home (they never talk to the HTTP service), and any op that *creates* a
 * message embeds a random id in its output, so such a send is not byte-exact.
 * These cases therefore cover deterministic reads, refusals and usage paths,
 * incl. in-process reads that answer from the seeded home without writing.
 */
export const cases: CliCase[] = [
  // Local refusals and usage, needing no op.
  { name: "msg-nope", argv: ["msg", "nope"], home: "basic", service: "none" },
  { name: "msg-send-arity", argv: ["msg", "send", "only-one"], home: "basic", service: "none" },
  { name: "msg-send-duplicate", argv: ["msg", "send", "--to", "human", "--to", "codex", "hi"], home: "basic", service: "none" },
  { name: "msg-send-missing-task", argv: ["msg", "send", missing, "hello"], home: "basic", service: "none" },
  { name: "msg-log-arity", argv: ["msg", "log"], home: "basic", service: "none" },
  { name: "msg-read-arity", argv: ["msg", "read"], home: "basic", service: "none" },
  { name: "msg-close-arity", argv: ["msg", "close"], home: "basic", service: "none" },
  { name: "msg-hook-bad", argv: ["msg", "hook", "stop"], home: "basic", service: "none" },
  { name: "msg-hook-bad-kind", argv: ["msg", "hook", "stop", "--planner", "gemini"], home: "basic", service: "none" },
  { name: "tree-usage", argv: ["tree"], home: "basic", service: "none" },
  { name: "tree-arity", argv: ["tree", "a", "b"], home: "basic", service: "none" },
  { name: "tree-missing", argv: ["tree", missing], home: "basic", service: "none" },

  // msg hook is fail-open: empty output, exit 0, for a non-blocking guard.
  { name: "msg-hook-stop", argv: ["msg", "hook", "stop", "--planner", "codex"], home: "basic", service: "none", stdin: "{}" },

  // Deterministic in-process reads over the seeded (empty) message store.
  { name: "msg-inbox", argv: ["msg", "inbox"], home: "basic", service: "none" },
  { name: "msg-inbox-all-json", argv: ["msg", "inbox", "--all", "--json"], home: "basic", service: "none" },
  { name: "msg-read-none", argv: ["msg", "read", "m-00000000000000-deadbeef"], home: "basic", service: "none" },
  { name: "msg-log-missing", argv: ["msg", "log", missing], home: "basic", service: "none" },
  { name: "msg-close-missing", argv: ["msg", "close", missing], home: "basic", service: "none" },

  // msg policy reads the effective guardrail (no mutation).
  { name: "msg-policy", argv: ["msg", "policy"], home: "basic", service: "none" },
  { name: "msg-policy-check", argv: ["msg", "policy", "--check", "--from", "human", "--to", "codex:worker", "--kind", "message"], home: "basic", service: "none" },
];