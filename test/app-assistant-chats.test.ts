import { expect, test } from "bun:test";
import { answeredBy, chatGroups, chatLine, type Candidate } from "../app/src/shell/assistant/chats";

const local: Candidate = { account: "localmodel", backend: "pacer", models: [], runners: [{ id: "opencode#localmodel" }] };
const claude: Candidate = { account: "work", backend: "executor", cli: "claude-code", models: [] };
const codex: Candidate = { account: "work", backend: "pacer", models: [], runners: [{ id: "codex#work" }] };

test("a chat carries the mark of the agent CLI or endpoint that answered", () => {
  expect(answeredBy("work", [local, claude])).toEqual({ agent: "claude-code", name: "Claude Code" });
  expect(answeredBy("localmodel", [local, claude])).toEqual({ agent: "opencode", name: "localmodel" });
});

test("an account offered both ways takes the way the assistant uses now", () => {
  expect(answeredBy("work", [codex, claude], { account: "work", cli: "claude-code" }).agent).toBe("claude-code");
  expect(answeredBy("work", [claude, codex], { account: "work" }).agent).toBe("codex");
});

test("an account the assistant no longer offers keeps its agent's mark, or its own name", () => {
  expect(answeredBy("old", [local], undefined, [{ id: "codex#old", account: "old" }])).toEqual({ agent: "codex", name: "old" });
  expect(answeredBy("claude", [])).toEqual({ agent: "claude-code", name: "claude" });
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
