import { describe, expect, test } from "bun:test";
import { assistantEntry } from "../app/src/shell/assistant-entry";
import { cardFailure, cardParams, defaultScope, parseFrames, reduceItems, rowsFor, scopeChoices, workSummary } from "../app/src/shell/assistant/model";
import type { JournalItem, ToolItem } from "../src/assistant/journal";
import type { ActionCard, TurnView } from "../src/assistant/types";

const card = (over: Partial<ActionCard> = {}): ActionCard => ({ id: "c", op: "dispatch.retry", params: { id: "t-1", expect_rev: 4 }, title: "Retry", summary: "s", editable: [{ name: "feedback", label: "Feedback", value: "" }], why: "", state: "pending", ...over });

describe("assistant app model", () => {
  test("scope choices appear only where a task or repository is in view, and a task wins by default", () => {
    expect(scopeChoices({}).map(c => c.value)).toEqual(["dispatch"]);
    const both = scopeChoices({ taskId: "t-1", repo: "/r", repoLabel: "node" });
    expect(both.map(c => c.value)).toEqual(["task", "dispatch", "repo"]);
    expect(both[2]!.label).toBe("Repository · node");
    expect(defaultScope(both)).toBe("task");
    expect(defaultScope(scopeChoices({ repo: "/r" }), "repo")).toBe("repo");
    expect(defaultScope(scopeChoices({}), "repo")).toBe("dispatch");
  });
  test("stream frames parse across chunk boundaries and ignore malformed ones", () => {
    const a = parseFrames('data: {"status":"Thinking…"}\n\ndata: {"del');
    expect(a.frames).toEqual([{ status: "Thinking…" }]);
    const b = parseFrames(`${a.rest}ta":"hi"}\n\ndata: not json\n\ndata: {"done":{"state":"done"}}\n\n`);
    expect(b.frames).toEqual([{ delta: "hi" }, { done: { state: "done" } }]);
    expect(b.rest).toBe("");
    expect(parseFrames(": keepalive\n\n").frames).toEqual([]);
  });
  test("edited card fields override the proposal, and an emptied optional field is dropped", () => {
    expect(cardParams(card(), { feedback: " use the cache " })).toEqual({ id: "t-1", expect_rev: 4, feedback: "use the cache" });
    expect(cardParams(card(), {})).toEqual({ id: "t-1", expect_rev: 4 });
    const answer = card({ op: "dispatch.answer", editable: [{ name: "text", label: "Answer", value: "yes" }], params: { id: "t-1", expect_rev: 4, text: "yes" } });
    expect(cardParams(answer, { text: "no" }).text).toBe("no");
  });
  test("a conflict reads as a stale card, never as a code", () => {
    expect(cardFailure({ code: "conflict" })).toMatchObject({ state: "stale" });
    expect(cardFailure({ code: "conflict" }).message).not.toMatch(/conflict/i);
    expect(cardFailure({ code: "not_allowed", message: "Paused." })).toEqual({ state: "failed", message: "Paused." });
  });
  test("the entry point delivers a request made before the sheet loaded, once, and reports availability", () => {
    const seen: unknown[] = [];
    assistantEntry.ask({ text: "early", newConversation: true });
    const off = assistantEntry.listen(r => seen.push(r));
    expect(seen).toEqual([{ text: "early", newConversation: true }]);
    assistantEntry.ask({ text: "later" });
    expect(seen).toHaveLength(2);
    off();
    let changes = 0;
    const stop = assistantEntry.watch(() => changes++);
    assistantEntry.setAvailable(true); assistantEntry.setAvailable(true); assistantEntry.setAvailable(false);
    expect([changes, assistantEntry.available()]).toEqual([2, false]);
    stop();
  });
});

const tool = (n: number, over: Partial<ToolItem> = {}): ToolItem => ({ id: `t1:t${n}`, turnId: "t1", seq: n + 1, rev: 1, kind: "tool", name: "task.list", category: "read", verb: "Read", target: "tasks", state: "done", ms: 400, output: null, truncated: false, ...over });
const q = (turnId = "t1"): JournalItem => ({ id: `${turnId}:q`, turnId, seq: 1, rev: 1, kind: "question", text: "why?" });
const answer = (over: Partial<Extract<JournalItem, { kind: "answer" }>> = {}): JournalItem => ({ id: "t1:a", turnId: "t1", seq: 9, rev: 1, kind: "answer", text: "Because.", state: "done", ...over });
const turn = (id: string, items: JournalItem[], cards: ActionCard[] = []): TurnView => ({ id, conversationId: "c", at: 0, question: "why?", answer: null, state: "done", error: null, account: null, usage: null, cards, citations: [], scope: { kind: "dispatch", days: 7 }, items });

describe("assistant journal reducer", () => {
  test("the same item twice leaves one; an older rev is ignored; a newer one replaces", () => {
    const once = reduceItems([], { item: tool(1) });
    expect(reduceItems(once, { item: tool(1) })).toEqual(once);
    expect(reduceItems(once, { item: tool(1, { rev: 0, state: "running" }) })).toEqual(once);
    expect(reduceItems(once, { item: tool(1, { rev: 2, state: "failed" }) })).toEqual([tool(1, { rev: 2, state: "failed" })]);
  });
  test("a snapshot after partial frames gives exactly the snapshot", () => {
    const partial = reduceItems(reduceItems([q()], { item: tool(1) }), { delta: "Hel" });
    expect(reduceItems(partial, { snapshot: [q(), tool(2)] })).toEqual([q(), tool(2)]);
  });
  test("deltas with no answer item start a local answer and keep growing it", () => {
    const items = reduceItems(reduceItems([q()], { delta: "Hel" }), { delta: "lo" });
    expect(items.at(-1)).toMatchObject({ id: "t1:a", kind: "answer", text: "Hello", state: "running", rev: 0 });
    expect(reduceItems(items, { item: answer({ text: "Hello." }) }).at(-1)).toMatchObject({ text: "Hello.", state: "done" });
  });
  test("a replayed delta after the finished answer item does not double the text", () => {
    const held = reduceItems([q()], { snapshot: [q(), answer()] });
    expect(reduceItems(held, { delta: "Because." })).toEqual(held);
  });
  test("status and done frames leave items alone", () => {
    const held = [q()];
    expect(reduceItems(held, { status: "x" })).toBe(held);
    expect(reduceItems(held, { done: { state: "done" } })).toBe(held);
  });
});

describe("assistant rows", () => {
  test("consecutive tools of one turn fold into one work row, live while any runs", () => {
    const done = rowsFor([turn("t1", [q(), tool(1), tool(2), answer()])], []);
    expect(done.map(r => r.kind)).toEqual(["question", "work", "answer"]);
    expect(done[1]).toMatchObject({ kind: "work", live: false, ms: 800 });
    const running = rowsFor([turn("t1", [q(), tool(1), tool(2, { state: "running", ms: null })])], []);
    expect(running[1]).toMatchObject({ kind: "work", live: true });
  });
  test("tools split by another item form separate work rows", () => {
    const rows = rowsFor([turn("t1", [q(), tool(1), { id: "t1:n", turnId: "t1", seq: 3, rev: 1, kind: "notice", text: "n" }, tool(5, { seq: 4 })])], []);
    expect(rows.map(r => r.kind)).toEqual(["question", "work", "notice", "work"]);
  });
  test("done, failed and dismissed cards become receipts; pending and stale make no row", () => {
    const states = ["done", "failed", "dismissed", "pending", "stale"] as const;
    const cards = states.map(s => card({ id: `c-${s}`, state: s }));
    const items: JournalItem[] = [q(), ...cards.map((c, n): JournalItem => ({ id: `t1:p:${c.id}`, turnId: "t1", seq: n + 2, rev: 1, kind: "proposal", cardId: c.id }))];
    const rows = rowsFor([turn("t1", items, cards)], []);
    expect(rows.flatMap(r => (r.kind === "receipt" ? [r.card.state] : []))).toEqual(["done", "failed", "dismissed"]);
    expect(rows).toHaveLength(4);
  });
  test("an item in both turns and live shows once, the higher rev winning, in turn order then seq", () => {
    const rows = rowsFor(
      [turn("t1", [q(), answer({ seq: 3 })]), turn("t2", [q("t2"), tool(1, { id: "t2:t1", turnId: "t2", state: "running", rev: 1 })])],
      [tool(1, { id: "t2:t1", turnId: "t2", state: "done", rev: 2 }), { ...answer({ id: "t2:a", turnId: "t2", seq: 5 }) }],
    );
    expect(rows.map(r => r.kind)).toEqual(["question", "answer", "question", "work", "answer"]);
    expect(rows[3]).toMatchObject({ kind: "work", live: false, tools: [{ state: "done", rev: 2 }] });
  });
  test("live items of a turn not yet listed follow the listed turns", () => {
    const rows = rowsFor([turn("t1", [q()])], [q("t9"), tool(1, { id: "t9:t1", turnId: "t9" })]);
    expect(rows.map(r => r.kind)).toEqual(["question", "question", "work"]);
  });
});

describe("workSummary", () => {
  test("reads count and time in plain words", () => {
    expect(workSummary([tool(1)])).toBe("Checked 1 thing · 0.4s");
    expect(workSummary([tool(1, { ms: 1500 }), tool(2, { ms: 1500 }), tool(3, { ms: 1000 })])).toBe("Checked 3 things · 4s");
    expect(workSummary([tool(1, { ms: null })])).toBe("Checked 1 thing · 0s");
  });
});
