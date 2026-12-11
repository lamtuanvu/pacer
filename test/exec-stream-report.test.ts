import { expect, test } from "bun:test";
import { claudeStreamReport } from "../src/exec/stream-report";

const events = [
  { type: "system", subtype: "init", session_id: "s" },
  { type: "assistant", message: { id: "m1", usage: { input_tokens: 3, output_tokens: 4 }, content: [{ type: "text", text: "working" }] } },
  { type: "result", subtype: "success", result: "Done: added the file.", usage: { input_tokens: 3, output_tokens: 9 } },
].map(e => JSON.stringify(e));

test("a headless Claude stream reports its final result text, not the raw events", () => {
  expect(claudeStreamReport("claude-code", events.join("\n"))).toBe("Done: added the file.");
});

test("plain pacer lines before the events are kept above the result", () => {
  expect(claudeStreamReport("claude-code", ["worktree: /w/x", "environment: sandboxed", ...events].join("\n"))).toBe("worktree: /w/x\nenvironment: sandboxed\n\nDone: added the file.");
});

test("output that is not a stream is left to the caller, also when a line of it is JSON", () => {
  expect(claudeStreamReport("claude-code", "just text\nmore")).toBeNull();
  expect(claudeStreamReport("claude-code", '{"ok":true,"files":2}\nwrote two files')).toBeNull();
});

test("Q9: a stream that ended before its result event (the agent was stopped after it reported) stores its last words, never the raw events", () => {
  const stopped = claudeStreamReport("claude-code", ["worktree: /w/x", ...events.slice(0, 2)].join("\n"))!;
  expect(stopped).toBe("worktree: /w/x\n\nworking");
  // An assistant event whose JSON is longer than the report keeps (the stored report is its tail) is never what is stored.
  const long = JSON.stringify({ type: "assistant", message: { id: "m2", content: [{ type: "tool_use", name: "Bash", input: { command: "x".repeat(5000) } }], container: null, stop_reason: null, usage: { input_tokens: 1 } } });
  const quiet = claudeStreamReport("claude-code", [events[0], long].join("\n"))!;
  expect(quiet).toBe("The agent's session ended before it gave its final result.");
  for (const out of [stopped, quiet]) expect(out).not.toMatch(/stop_reason|"usage"|\{"type"/);
});


test("headless output from other agents keeps JSON lines with Claude event names", () => {
  const stdout = '{"type":"result","files":2}\nFinished processing the records.';
  expect(claudeStreamReport("codex", stdout)).toBeNull();
  expect(claudeStreamReport("opencode", stdout)).toBeNull();
});
