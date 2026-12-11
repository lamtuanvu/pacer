import { expect, test } from "bun:test";
import { claudeStreamReport } from "../src/exec/stream-report";

const events = [
  { type: "system", subtype: "init", session_id: "s" },
  { type: "assistant", message: { id: "m1", usage: { input_tokens: 3, output_tokens: 4 }, content: [{ type: "text", text: "working" }] } },
  { type: "result", subtype: "success", result: "Done: added the file.", usage: { input_tokens: 3, output_tokens: 9 } },
].map(e => JSON.stringify(e));

test("a headless Claude stream reports its final result text, not the raw events", () => {
  expect(claudeStreamReport(events.join("\n"))).toBe("Done: added the file.");
});

test("plain pacer lines before the events are kept above the result", () => {
  expect(claudeStreamReport(["worktree: /w/x", "environment: sandboxed", ...events].join("\n"))).toBe("worktree: /w/x\nenvironment: sandboxed\n\nDone: added the file.");
});

test("output that is not a stream, or a stream with no result, is left to the caller", () => {
  expect(claudeStreamReport("just text\nmore")).toBeNull();
  expect(claudeStreamReport(events.slice(0, 2).join("\n"))).toBeNull();
});
