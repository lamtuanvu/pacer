import { expect, test } from "bun:test";
import { answeredBy, chatGroups, chatLine, type Candidate } from "../app/src/shell/assistant/chats";

const local: Candidate = { account: "localmodel", backend: "pacer", models: [], runners: [{ id: "opencode#localmodel" }] };
const claude: Candidate = { account: "work", backend: "executor", cli: "claude-code", models: [] };
const both: Candidate = { account: "work", backend: "pacer", models: [], runners: [{ id: "opencode#work" }] };

test("a chat carries the mark of the agent CLI or endpoint that answered", () => {
  expect(answeredBy("work", [local, claude])).toEqual({ agent: "claude-code", name: "Claude Code" });
  // pacer's agent calls the endpoint itself: the OpenCode runner set up on the same account is not what answered.
  expect(answeredBy("localmodel", [local, claude])).toEqual({ agent: "localmodel", name: "localmodel" });
  expect(answeredBy("byteplus", [{ ...local, account: "byteplus", runners: [{ id: "opencode#byteplus" }] }]).agent).toBe("byteplus");
});

test("an account offered both ways takes the way the assistant uses now", () => {
  expect(answeredBy("work", [both, claude], { account: "work", cli: "claude-code" }).agent).toBe("claude-code");
  expect(answeredBy("work", [claude, both], { account: "work" }).agent).toBe("work");
  // Where it is known which way answered, that is the one shown, whatever the assistant uses now.
  expect(answeredBy("work", [claude, both], { account: "work", cli: "claude-code" }, [], "pacer").agent).toBe("work");
  expect(answeredBy("work", [claude, both], { account: "work" }, [], "executor")).toEqual({ agent: "claude-code", name: "Claude Code" });
});

test("an account the assistant no longer offers keeps its agent's mark, or its own name", () => {
  expect(answeredBy("old", [local], undefined, [{ id: "codex#old", account: "old" }])).toEqual({ agent: "codex", name: "old" });
  expect(answeredBy("claude", [])).toEqual({ agent: "claude-code", name: "claude" });
  // OpenCode's account may have answered through pacer's agent: without knowing, no vendor is named.
  expect(answeredBy("old", [], undefined, [{ id: "opencode#old", account: "old" }])).toEqual({ agent: "old", name: "old" });
  expect(answeredBy("old", [], undefined, [{ id: "opencode#old", account: "old" }], "executor").agent).toBe("opencode");
  expect(answeredBy("old", [claude], undefined, [{ id: "codex#old", account: "old" }], "pacer").agent).toBe("old");
  expect(answeredBy("gone", [])).toEqual({ agent: "gone", name: "gone" });
});

test("a chat says in words that it is answering, or when it last did", () => {
  const now = new Date(2026, 11, 7, 15, 0).getTime() / 1000;
  expect(chatLine({ id: "c", running: true, updatedAt: now }, "Codex", now)).toBe("Codex · answering now");
  expect(chatLine({ id: "c", running: false, updatedAt: now - 3600 }, "Codex", now)).toBe("Codex · 14:00");
  expect(chatLine({ id: "c", updatedAt: now - 86400 }, null, now)).toBe("Yesterday 15:00");
});

test("chats are grouped by day and keep their order", () => {
  const now = new Date(2026, 11, 7, 15, 0).getTime() / 1000;
  const groups = chatGroups([{ id: "a", updatedAt: now }, { id: "b", updatedAt: now - 2 * 86400 }, { id: "c", updatedAt: now - 3 * 86400 }, { id: "d", updatedAt: now - 9 * 86400 }], now);
  expect(groups.map(g => [g.label, g.chats.map(c => c.id)])).toEqual([["Today", ["a"]], ["Earlier this week", ["b", "c"]], ["Older", ["d"]]]);
});
