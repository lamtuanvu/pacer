import { describe, expect, test } from "bun:test";
import { assistantEntry } from "../app/src/shell/assistant-entry";
import { cardFailure, cardLabel, cardParams, contextView, defaultScope, parseFrames, reduceItems, rowsFor, scopeChoices, workSummary } from "../app/src/shell/assistant/model";
import { addPills, agentRows, matchCommands, mentionGroups, parsePills, toMention, fold, keepSettled, settleToken, tokenAt, wordAt, type Pill } from "../app/src/shell/assistant/menus";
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
  test("a reset drops the local answer a failed run left, and the next deltas start it again", () => {
    const failed = reduceItems(reduceItems([q()], { delta: "Partial ans" }), { delta: "wer" });
    const reset = reduceItems(failed, { reset: true } as never);
    expect(reset).toEqual([q()]);
    expect(reduceItems(reset, { delta: "Fresh." }).at(-1)).toMatchObject({ text: "Fresh.", rev: 0 });
    // A server answer item is final: a reset does not touch it.
    const held = reduceItems([q()], { snapshot: [q(), answer()] });
    expect(reduceItems(held, { reset: true } as never)).toEqual(held);
  });
  test("a status frame leaves items alone", () => {
    const held = [q()];
    expect(reduceItems(held, { status: "x" })).toBe(held);
  });
  test("done settles the local answer so it no longer reads as running", () => {
    const streamed = reduceItems([q()], { delta: "Hi" });
    expect(reduceItems(streamed, { done: { state: "done" } }).at(-1)).toMatchObject({ text: "Hi", state: "done", rev: 0 });
    expect(reduceItems(streamed, { done: { state: "cancelled" } }).at(-1)).toMatchObject({ text: "Hi", state: "cancelled" });
  });
  test("done of a failed turn with no text makes a visible answer carrying the error", () => {
    const items = reduceItems([q()], { done: { state: "error", error: "It broke." } });
    expect(items.at(-1)).toMatchObject({ id: "t1:a", kind: "answer", text: "It broke.", state: "error" });
    expect(rowsFor([turn("t1", items)], []).map(r => r.kind)).toEqual(["question", "answer"]);
  });
  test("done of a plain finished turn with no answer adds nothing; a cancelled one keeps a row", () => {
    const held = [q()];
    expect(reduceItems(held, { done: { state: "done" } })).toBe(held);
    expect(reduceItems(held, { done: { state: "cancelled" } }).at(-1)).toMatchObject({ kind: "answer", text: "", state: "cancelled" });
  });
  test("done does not touch a server answer item", () => {
    const held = [q(), answer()];
    expect(reduceItems(held, { done: { state: "error", error: "x" } })).toBe(held);
  });
  test("the turnId argument names the local answer when no item is held", () => {
    expect(reduceItems([], { delta: "Hi" }, "t7")).toEqual([{ id: "t7:a", turnId: "t7", kind: "answer", seq: Number.MAX_SAFE_INTEGER, rev: 0, text: "Hi", state: "running" }]);
  });
  test("a delta with no known turn is dropped", () => {
    const none: JournalItem[] = [];
    expect(reduceItems(none, { delta: "Hi" })).toBe(none);
  });
  test("the local answer sorts after tools that arrive later and yields to the server item", () => {
    const items = reduceItems(reduceItems([q()], { delta: "Hi" }), { item: tool(1) });
    expect(rowsFor([turn("t1", items)], []).map(r => r.kind)).toEqual(["question", "work", "answer"]);
    const final = reduceItems(items, { item: answer({ seq: 3 }) });
    expect(final.filter(i => i.kind === "answer")).toHaveLength(1);
  });
  test("a reconnect shows each tool and the answer text once", () => {
    let items = reduceItems([], { snapshot: [q()] });
    items = reduceItems(items, { item: tool(1, { state: "running", ms: null }) });
    items = reduceItems(items, { delta: "Bec" });
    // New connection: the snapshot holds the finished items, then the frames replay.
    items = reduceItems(items, { snapshot: [q(), tool(1), answer()] });
    items = reduceItems(items, { delta: "Bec" });
    items = reduceItems(items, { delta: "ause." });
    items = reduceItems(items, { item: tool(1) });
    const rows = rowsFor([], items);
    expect(rows.map(r => r.kind)).toEqual(["question", "work", "answer"]);
    expect(rows[1]).toMatchObject({ tools: [{ id: "t1:t1" }] });
    expect(rows[2]).toMatchObject({ item: { text: "Because." } });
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
  test("an answer with no text is dropped unless it is an error, cancelled or refused", () => {
    const kinds = (state: TurnView["state"]) => rowsFor([turn("t1", [q(), answer({ text: "", state })])], []).map(r => r.kind);
    expect(kinds("done")).toEqual(["question"]);
    expect(kinds("running")).toEqual(["question"]);
    for (const state of ["error", "cancelled", "refused"] as const) expect(kinds(state)).toEqual(["question", "answer"]);
  });
  test("on a rev tie the turn's own item is kept", () => {
    const rows = rowsFor([turn("t1", [q(), tool(1, { state: "done" })])], [tool(1, { state: "running" })]);
    expect(rows[1]).toMatchObject({ live: false, tools: [{ state: "done" }] });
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
  test("a card is named by its question, else by its title and subject", () => {
    expect(cardLabel(card({ question: "Retry Fix updater banner?", subject: "Fix updater banner", title: "Retry task" }))).toBe("Retry Fix updater banner");
    expect(cardLabel(card({ title: "Pause delegation" }))).toBe("Pause delegation");
    expect(cardLabel(card({ title: "Retry task", subject: "Fix updater banner" }))).toBe("Retry task Fix updater banner");
  });
});

describe("follow-up queue", () => {
  const store = new Map<string, string>();
  const real = (globalThis as any).sessionStorage;
  const install = (impl: unknown) => Object.defineProperty(globalThis, "sessionStorage", { value: impl, configurable: true });
  const fake = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => void store.set(k, v), removeItem: (k: string) => void store.delete(k) };
  const reset = () => { store.clear(); install(fake); };
  const restore = () => install(real);

  test("follow-ups wait in order, five at most per chat, and each chat has its own", async () => {
    reset();
    try {
      const q = await import("../app/src/shell/assistant/queue");
      for (let n = 1; n <= 5; n++) expect(q.enqueue("c1", `i${n}`, `text ${n}`)).toEqual({ id: `i${n}`, text: `text ${n}` });
      expect(q.enqueue("c1", "i6", "text 6")).toBeNull();
      expect(q.list("c1").map(i => i.id)).toEqual(["i1", "i2", "i3", "i4", "i5"]);
      expect(q.list("c2")).toEqual([]);
      expect(q.enqueue("c2", "j1", "other chat")).not.toBeNull();
      q.remove("c1", "i2");
      expect(q.list("c1").map(i => i.id)).toEqual(["i1", "i3", "i4", "i5"]);
      expect(q.list("c2").map(i => i.text)).toEqual(["other chat"]);
      // It survives a reload of the tab: the next read comes from storage.
      expect(JSON.parse(store.get(q.QUEUE_KEY)!).c1).toHaveLength(4);
      for (const id of ["i1", "i3", "i4", "i5"]) q.remove("c1", id);
      expect(JSON.parse(store.get(q.QUEUE_KEY)!)).toEqual({ c2: [{ id: "j1", text: "other chat" }] });
    } finally { restore(); }
  });

  test("malformed storage is ignored and unavailable storage still queues in memory", async () => {
    const q = await import("../app/src/shell/assistant/queue");
    reset();
    try {
      for (const junk of ["not json", "[]", "null", '{"c1":"x"}', '{"c1":[1,null,{"id":5},{"id":"a","text":"ok"},{"id":"","text":"x"}]}']) {
        store.set(q.QUEUE_KEY, junk);
        expect(() => q.list("c1")).not.toThrow();
        expect(q.list("c1").every(i => typeof i.id === "string" && typeof i.text === "string")).toBe(true);
      }
      expect(q.list("c1")).toEqual([{ id: "a", text: "ok" }]);
      install({ getItem: () => { throw new Error("denied"); }, setItem: () => { throw new Error("denied"); } });
      expect(() => q.enqueue("m", "k1", "kept in memory")).not.toThrow();
      expect(q.list("m").map(i => i.id)).toEqual(["k1"]);
      q.remove("m", "k1");
      expect(q.list("m")).toEqual([]);
    } finally { restore(); }
  });

  test("an item keeps its scope and a sending mark, may move to the head, and old items without a scope still read", async () => {
    reset();
    try {
      const q = await import("../app/src/shell/assistant/queue");
      const scope = { kind: "repo" as const, repo: "/r" };
      q.enqueue("c1", "a", "one", scope); q.enqueue("c1", "b", "two");
      expect(q.list("c1")).toEqual([{ id: "a", text: "one", scope }, { id: "b", text: "two" }]);
      q.mark("c1", "b", true);
      expect(q.list("c1")[1]).toMatchObject({ id: "b", sending: true });
      expect(JSON.parse(store.get(q.QUEUE_KEY)!).c1[1].sending).toBe(true);
      q.mark("c1", "b", false);
      expect(q.list("c1")[1]!.sending).toBeUndefined();
      q.toHead("c1", "b");
      expect(q.list("c1").map(i => i.id)).toEqual(["b", "a"]);
      store.set(q.QUEUE_KEY, JSON.stringify({ c1: [{ id: "x", text: "old" }, { id: "y", text: "bad scope", scope: 5, sending: "yes" }] }));
      expect(q.list("c1")).toEqual([{ id: "x", text: "old" }, { id: "y", text: "bad scope" }]);
    } finally { restore(); }
  });

  test("an item keeps its mentions, and one stored before mentions, or with broken ones, still reads", async () => {
    reset();
    try {
      const q = await import("../app/src/shell/assistant/queue");
      const mentions = [{ kind: "task" as const, id: "t-1", label: "Fix it" }];
      q.enqueue("c9", "a", "one", undefined, mentions); q.enqueue("c9", "b", "two", undefined, []);
      q.mark("c9", "a", true); q.toHead("c9", "b");
      expect(q.list("c9")).toEqual([{ id: "b", text: "two" }, { id: "a", text: "one", mentions, sending: true }]);
      store.set(q.QUEUE_KEY, JSON.stringify({ c9: [{ id: "x", text: "old" }, { id: "y", text: "bad", mentions: "all" }, { id: "z", text: "half", mentions: [{ kind: "task" }, ...mentions] }] }));
      expect(q.list("c9")).toEqual([{ id: "x", text: "old" }, { id: "y", text: "bad" }, { id: "z", text: "half", mentions }]);
    } finally { restore(); }
  });

  test("storage keeps no empty chats and at most ten, the most recently written", async () => {
    reset();
    try {
      const q = await import("../app/src/shell/assistant/queue");
      for (let n = 1; n <= 12; n++) q.enqueue(`chat-${n}`, `i${n}`, "t");
      const kept = Object.keys(JSON.parse(store.get(q.QUEUE_KEY)!));
      expect(kept).toHaveLength(10);
      expect(kept).not.toContain("chat-1");
      expect(kept).toContain("chat-12");
      store.set(q.QUEUE_KEY, JSON.stringify({ empty: [], other: [{ id: "k", text: "t" }] }));
      q.remove("other", "nope");
      expect(JSON.parse(store.get(q.QUEUE_KEY)!)).toEqual({ other: [{ id: "k", text: "t" }] });
    } finally { restore(); }
  });
});

describe("a service that sends no journal", () => {
  const old = (over: Partial<TurnView>): TurnView => { const { items: _none, ...rest } = turn("t1", []); return { ...rest, ...over } as TurnView; };
  const shape = (t: TurnView, live: JournalItem[] = []) => rowsFor([t], live).map(r => [r.kind, "item" in r && "text" in r.item ? r.item.text : ""]);
  test("its turns are drawn from the question and the answer", () => {
    expect(shape(old({ answer: "Because." }))).toEqual([["question", "why?"], ["answer", "Because."]]);
    expect(shape({ ...old({ answer: "Because." }), items: [] })).toEqual([["question", "why?"], ["answer", "Because."]]);
    expect(shape(old({ state: "cancelled" }))).toEqual([["question", "why?"], ["answer", ""]]);
    // A running turn's streamed answer is drawn once, beside its question.
    expect(shape(old({ state: "running" }), [answer({ rev: 0, text: "so far", state: "running" })])).toEqual([["question", "why?"], ["answer", "so far"]]);
  });
  test("a turn with a journal is drawn from the journal alone", () => {
    expect(shape({ ...turn("t1", [q(), answer()]), answer: "Because." })).toEqual([["question", "why?"], ["answer", "Because."]]);
  });
});

describe("composer menus", () => {
  const unmark = (marked: string) => marked.split("|").join("");
  const at = (marked: string) => { const caret = marked.indexOf("|"); return tokenAt(unmark(marked), caret); };
  test("a slash opens the commands only while it is the whole message", () => {
    expect(at("/|")).toEqual({ kind: "command", from: 0, to: 1, query: "" });
    expect(at("/su|")).toMatchObject({ kind: "command", query: "su" });
    expect(at("/SU|")).toMatchObject({ query: "su" });
    for (const text of ["/usr/bin|", "/new chat|", "/new |", " /su|", "see /su|", "/su| now", "|/su", "/su-1|"]) expect(at(text)).toBeNull();
  });
  test("an at sign opens mentions at the start of a word, never inside a word or an email", () => {
    expect(at("@|")).toEqual({ kind: "mention", from: 0, to: 1, query: "" });
    expect(at("why did @upd| fail")).toEqual({ kind: "mention", from: 8, to: 12, query: "upd" });
    expect(at("(@cur|")).toMatchObject({ from: 1, query: "cur" });
    // Only what is typed up to the caret: the rest of the word is not the mention's.
    expect(at("@up|date now")).toEqual({ kind: "mention", from: 0, to: 3, query: "up" });
    // The sentence's marks end it, and an unfinished accented word is one.
    for (const text of ["@codex?|", "(@codex)|", "@codex,|"]) expect(at(text)).toBeNull();
    expect(at("xem @việ|")).toMatchObject({ query: "việ" });
    expect(at("xem @vie\u0323\u0302|")).toMatchObject({ query: "việ" });
    for (const text of ["me@example|", "me@|", "a@@b|", "@ |", "@one two|", "|@x"]) expect(at(text)).toBeNull();
  });
  test("a chosen mention keeps what was typed, and a bare at sign says the kind of thing it is", () => {
    const chosen = (marked: string, kind: Pill["kind"] = "task") => {
      const text = unmark(marked), token = at(marked)!, { insert, caret } = settleToken(text, token, kind), next = text.slice(0, token.to) + insert + text.slice(token.to);
      return `${next.slice(0, caret)}|${next.slice(caret)}`;
    };
    expect(chosen("why did @upd| fail")).toBe("why did @upd |fail");
    expect(chosen("why @upd|")).toBe("why @upd |");
    expect(chosen("compare @ban|banner, then")).toBe("compare @ban |banner, then");
    expect(chosen("look at (@upd|)")).toBe("look at (@upd|)");
    expect(chosen("why did @| fail")).toBe("why did @task |fail");
    expect(chosen("@|", "executor")).toBe("@agent |");
    expect(chosen("(@|)", "repo")).toBe("(@repository|)");
  });
  test("a settled mention survives edits around it, and only an edit to it unsettles it", () => {
    const text = "why did @upd fail", settled = [{ from: 8, word: "@upd" }];
    expect(wordAt(text, 8)).toBe("@upd");
    expect(keepSettled(settled, text, "and why did @upd fail")).toEqual([{ from: 12, word: "@upd" }]);
    expect(keepSettled(settled, text, "why did @updfail")).toEqual([]);
    expect(keepSettled(settled, text, "why did @upd ")).toEqual(settled);
    expect(keepSettled(settled, "why did @upd ", "why did @upd")).toEqual(settled);
    expect(keepSettled(settled, "why did @upd", "why did @upd?")).toEqual(settled);
    for (const edited of ["why did @up fail", "why did @updx fail", "why did @uxpd fail", "why did upd fail", ""]) expect(keepSettled(settled, text, edited)).toEqual([]);
    // Text that came from elsewhere meanwhile.
    expect(keepSettled(settled, "", "w")).toEqual([]);
  });
  test("searching and commands look past case and accents", () => {
    expect(fold("Việc CẦN Đọc")).toBe("viec can doc");
    expect(at("/ré|")).toMatchObject({ kind: "command", query: "re" });
    const codex = [{ kind: "executor" as const, id: "codex", label: "Codex", meta: "" }];
    for (const query of ["codẽ", "CODE"]) expect(mentionGroups(query, codex, [], [])).toHaveLength(1);
  });
  test("pills: no item twice, at most five, and stored ones that do not validate are dropped", () => {
    const pill = (n: number): Pill => ({ kind: "task", id: `t-${n}`, label: `Task ${n}` });
    expect(addPills([pill(1)], [pill(1), pill(2)])).toEqual([pill(1), pill(2)]);
    expect(addPills([], [1, 2, 3, 4, 5, 6].map(pill))).toHaveLength(5);
    expect(parsePills("")).toEqual([]);
    expect(parsePills("{")).toEqual([]);
    expect(parsePills(JSON.stringify([{ ...pill(1), extra: 1 }, { kind: "file", id: "x", label: "x" }, null, { kind: "task", id: "", label: "" }]))).toEqual([pill(1)]);
    expect(toMention({ kind: "repo", id: "github.com/a/b", label: "a/b" })).toEqual({ kind: "repo", repo: "github.com/a/b" });
    expect(toMention({ kind: "executor", id: "team", label: "Codex · team" })).toEqual({ kind: "executor", id: "team" });
  });
  test("an agent's mention is its account, once, under pacer's own name for it", () => {
    const rows = agentRows([{ id: "codex#team@devbox", account: "team", state: "ready" }, { id: "codex#team", account: "team", state: "busy" }, { id: "cursor", account: "cursor", state: "down" }]);
    expect(rows.map(r => [r.id, r.label, r.meta])).toEqual([["team", "Codex · team", "Ready"], ["cursor", "Cursor", "Unavailable"]]);
  });
  test("the mention menu lists at most eight, and a short group leaves its room to the others", () => {
    const rows = (kind: Pill["kind"], n: number) => Array.from({ length: n }, (_, i) => ({ kind, id: `${kind}-${i}`, label: `${kind} ${i}`, meta: "" }));
    const sizes = (g: ReturnType<typeof mentionGroups>) => g.map(x => [x.title, x.rows.length]);
    expect(sizes(mentionGroups("", rows("executor", 9), rows("task", 9), rows("repo", 9)))).toEqual([["Agents", 2], ["Tasks", 4], ["Repositories", 2]]);
    expect(sizes(mentionGroups("", rows("executor", 9), [], []))).toEqual([["Agents", 8]]);
    // While more may come, none takes another's room, so nothing listed goes away again.
    expect(sizes(mentionGroups("", rows("executor", 9), [], [], false))).toEqual([["Agents", 2]]);
    expect(sizes(mentionGroups("", rows("executor", 1), rows("task", 9), []))).toEqual([["Agents", 1], ["Tasks", 7]]);
    expect(sizes(mentionGroups("executor 3", rows("executor", 9), rows("task", 1), rows("repo", 2)))).toEqual([["Agents", 1], ["Tasks", 1]]);
  });
  test("commands match by their first letters", () => {
    const commands = ["new", "summarise", "scope", "fork", "resume"].map(name => ({ name, what: "", blocked: null, run: () => {} }));
    const names = (q: string) => matchCommands(commands, q).map(c => c.name);
    expect(names("")).toHaveLength(5);
    expect(names("su")).toEqual(["summarise"]);
    expect(names("s")).toEqual(["summarise", "scope"]);
    expect(names("usr")).toEqual([]);
  });
  test("the context figure in words: the CLI's own, an estimate, never over 100%, and none", () => {
    expect(contextView({ used: 76_000, max: 200_000, estimated: false })).toEqual({ percent: 38, caption: "38% used · 76k of 200k tokens", short: "context 38%" });
    expect(contextView({ used: 12_160, max: 32_000, estimated: true })).toEqual({ percent: 38, caption: "about 38% used (estimated)", short: "context about 38%" });
    expect(contextView({ used: 300, max: 200, estimated: false })!.percent).toBe(100);
    for (const none of [null, undefined, { used: 1, max: 0, estimated: false }, { used: NaN, max: 5, estimated: false }, {} as never]) expect(contextView(none)).toBeNull();
  });
  test("a context frame changes no row", () => {
    const items = [{ id: "t1:q", turnId: "t1", kind: "question" as const, seq: 0, rev: 0, text: "why?" }];
    expect(reduceItems(items, { context: { used: 1, max: 2, estimated: true } }, "t1")).toBe(items);
  });
});
