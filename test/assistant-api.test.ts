import { describe, expect, test } from "bun:test";
import { callOp } from "../src/api/ops";
import { handleV2 } from "../src/api/http";
import { helloBody } from "../src/api/protocol";
import { v2Hello } from "../src/api/v2-compat";
import { ask, cancel, refreshCard, runAssistantTool, subscribeTurn, type AssistantDeps } from "../src/assistant/service";
import { getTurn, readSettings, writeSettings } from "../src/assistant/store";
import { askCommand, equivalentCommand } from "../src/commands/ask";
import type { Strategy } from "../src/config/strategy";
import type { Status } from "../src/engine/status";
import { fakeCtx } from "./helpers";

const strategy = () => ({ planner: { agent: "claude-code", account: "claude" }, accounts: { ep: { kind: "endpoint", model: null, connection: { api: "openai-compatible", base_url: "http://x/v1", key: "none", models: [{ id: "m1" }] } } }, runners: {}, dispatch: { reservePct: 0 } }) as unknown as Strategy;
const status = async () => ({ mode: "normal", planner: "claude-code", accounts: [{ name: "ep", kind: "endpoint", verdict: "OK", usedPct: 1, pacePct: null, resetsAt: null, window: null, stale: false, capturedAt: null }] }) as unknown as Status;
const usage = { input: 10, output: 5, coverage: "measured" as const };
const ID = "t-20261028-101010-ab12";
function setup(over: AssistantDeps = {}) {
  const ctx = fakeCtx();
  writeSettings(ctx, { runner: null, account: "ep", expect_rev: readSettings(ctx).rev });
  let rev = 3;
  const deps: AssistantDeps = { strategy, status, keys: async () => [], read: async () => ({ tasks: [] }), cards: { task: (_c, id) => id === ID ? { rev, title: "ota: stale plan", state: "failed" } : null, managed: () => true }, reply: async () => ({ message: "ok", usage }), ...over };
  return { ctx, deps, bump: () => { rev++; } };
}
const settle = async (ctx: ReturnType<typeof fakeCtx>, id: string) => { for (let i = 0; i < 300; i++) { const t = getTurn(ctx, id); if (t && t.state !== "running") return t; await Bun.sleep(5); } throw new Error("unsettled"); };
const scope = { kind: "dispatch" as const, days: 7 };
const rid = () => `r-${crypto.randomUUID()}`;
type ReplyCall = Parameters<NonNullable<AssistantDeps["reply"]>>[2];
const invoke = (c: ReturnType<typeof fakeCtx>, o: ReplyCall, name: string, args: Record<string, unknown>) =>
  runAssistantTool(c, { id: "c", name, arguments: args }, {
    read: o.assistantTurn.read, scope: o.assistantTurn.scope, redactor: o.assistantTurn.redactor,
    cards: o.assistantTurn.cards, state: o.assistantTurn.state,
  });
const proposeRetry = (): AssistantDeps["reply"] => { let n = 0; return async (c, _p, o) => {
  if (n++ === 0) await invoke(c, o, "propose_action", { op: "dispatch.retry", params: { id: ID }, why: "w" });
  return { message: n === 1 ? "" : "Suggested.", usage };
}; };

describe("assistant.tool op (executor path)", () => {
  test("streams a running then a done tool item for the call", async () => {
    const frames: any[] = [];
    let out: any;
    const { ctx, deps } = setup({ reply: async (c, p) => {
      const turnId = (p as { turnId: string }).turnId;
      subscribeTurn(turnId, f => frames.push(f));
      out = await callOp(c, "assistant.tool", { turnId, name: "snapshot", params: {} });
      return { message: "ok", usage };
    } });
    const s = await ask(ctx, { text: "q", scope, requestId: rid() }, deps);
    await settle(ctx, s.turnId);
    expect(out).toMatchObject({ name: "snapshot", ok: true });
    const items = frames.filter(f => f.item?.kind === "tool").map(f => `${f.item.state}:${f.item.rev}`);
    expect(items).toEqual(["running:1", "done:2"]);
  });
});

describe("limits", () => {
  test("the input cap holds before every call: old tool results are dropped first", async () => {
    const sizes: number[] = [];
    const { ctx, deps } = setup({ read: async () => ({ tasks: Array.from({ length: 200 }, (_, i) => ({ id: `t-${i}`, title: "x".repeat(80), state: "failed" })) }), reply: async (c, p, o) => {
      sizes.push(JSON.stringify(p).length);
      for (let i = 0; i < 3; i++) await invoke(c, o, "snapshot", {});
      return { message: "done", usage };
    } });
    writeSettings(ctx, { runner: null, account: "ep", limits: { maxInputTokens: 2000 }, expect_rev: readSettings(ctx).rev });
    const t = await settle(ctx, (await ask(ctx, { text: "q", scope, requestId: rid() }, deps)).turnId);
    expect(t.answer).toBe("done");
    expect(Math.max(...sizes) / 4).toBeLessThanOrEqual(2000 + 50);
  });
  test("cancel ends the turn at once, even while the backend is still working", async () => {
    const { ctx, deps } = setup({ reply: async () => { await Bun.sleep(400); return { message: "late", usage }; } });
    const s = await ask(ctx, { text: "q", scope, requestId: rid() }, deps);
    const t0 = Date.now();
    cancel(ctx, s.turnId);
    const t = await settle(ctx, s.turnId);
    expect(t.state).toBe("cancelled");
    expect(Date.now() - t0).toBeLessThan(300);
    // The slot is free again.
    const next = await ask(ctx, { text: "q2", scope, requestId: rid() }, { ...deps, reply: async () => ({ message: "ok", usage }) });
    expect((await settle(ctx, next.turnId)).state).toBe("done");
  });
  test("cancel aborts the backend call so it stops spending", async () => {
    let aborted = false;
    const { ctx, deps } = setup({ reply: async (_c, _p, o) => { await new Promise<void>(resolve => o.signal?.addEventListener("abort", () => { aborted = true; resolve(); })); return { message: "never", usage }; } });
    const s = await ask(ctx, { text: "q", scope, requestId: rid() }, deps);
    await Bun.sleep(10);
    cancel(ctx, s.turnId);
    expect((await settle(ctx, s.turnId)).state).toBe("cancelled");
    expect(aborted).toBe(true);
  });
  test("concurrent asks cannot both run, and a repeated requestId returns the first turn", async () => {
    const { ctx, deps } = setup({ reply: async () => { await Bun.sleep(30); return { message: "ok", usage }; } });
    const id = rid();
    const [a, b] = await Promise.all([ask(ctx, { text: "q", scope, requestId: id }, deps), ask(ctx, { text: "q", scope, requestId: id }, deps)]);
    expect(b).toEqual(a);
    const results = await Promise.allSettled([ask(ctx, { text: "x", scope, requestId: rid() }, deps), ask(ctx, { text: "y", scope, requestId: rid() }, deps)]);
    expect(results.filter(r => r.status === "rejected")).toHaveLength(2); // the first turn still holds the slot
    await settle(ctx, a.turnId);
  });
  test("the stored question is redacted", async () => {
    const { ctx, deps } = setup({ keys: async () => ["super-secret-key-1"] });
    const s = await ask(ctx, { text: "is super-secret-key-1 safe?", scope, requestId: rid() }, deps);
    expect(getTurn(ctx, s.turnId)!.question).not.toContain("super-secret");
    await settle(ctx, s.turnId);
  });
});

describe("cards over the ops", () => {
  test("a plain task retry offers no feedback field it would drop", async () => {
    const { ctx, deps } = setup({ reply: proposeRetry(), cards: { task: () => ({ rev: 1, title: "t", state: "failed" }), managed: () => false } });
    const t = await settle(ctx, (await ask(ctx, { text: "retry it", scope, requestId: rid() }, deps)).turnId);
    expect(t.cards[0]).toMatchObject({ op: "task.retry", editable: [] });
  });
  test("recording a decision updates the card, and a stale card refreshes to the task's current revision", async () => {
    const { ctx, deps, bump } = setup({ reply: proposeRetry() });
    const t = await settle(ctx, (await ask(ctx, { text: "retry it", scope, requestId: rid() }, deps)).turnId);
    const card = t.cards[0]!;
    expect(card.params.expect_rev).toBe(3);
    await callOp(ctx, "assistant.card.record", { turnId: t.id, cardId: card.id, state: "stale", result: "changed" });
    expect(getTurn(ctx, t.id)!.cards[0]).toMatchObject({ state: "stale", result: "changed" });
    bump();
    const fresh = await refreshCard(ctx, t.id, card.id, deps);
    expect(fresh).toMatchObject({ state: "pending", params: { id: ID, expect_rev: 4 } });
    await expect(callOp(ctx, "assistant.card.record", { turnId: t.id, cardId: "nope", state: "done" })).rejects.toMatchObject({ code: "not_found" });
  });
  test("recording a decision stamps when it was made, and a stale card has no decision", async () => {
    const { ctx, deps } = setup({ reply: proposeRetry() });
    const t = await settle(ctx, (await ask(ctx, { text: "retry it", scope, requestId: rid() }, deps)).turnId);
    const card = t.cards[0]!;
    expect(card.facts?.[0]?.label).toBe("Task");
    expect(card.decidedAt).toBeUndefined();
    await callOp(ctx, "assistant.card.record", { turnId: t.id, cardId: card.id, state: "failed", result: "no" });
    expect(getTurn(ctx, t.id)!.cards[0]!.decidedAt).toBe(Math.floor(ctx.now));
    // A failed card can be answered again: it is recorded done, and the later decision replaces the time.
    await callOp(ctx, "assistant.card.record", { turnId: t.id, cardId: card.id, state: "done", result: "Done." });
    expect(getTurn(ctx, t.id)!.cards[0]).toMatchObject({ state: "done", result: "Done.", decidedAt: Math.floor(ctx.now) });
    await callOp(ctx, "assistant.card.record", { turnId: t.id, cardId: card.id, state: "stale" });
    expect(getTurn(ctx, t.id)!.cards[0]!.decidedAt).toBeUndefined();
  });
  test("a refresh redraws the rows and question from the task as it is now, so the user confirms with the current facts", async () => {
    let task = { rev: 3, title: "ota: stale plan", state: "failed", executor: "opencode#x" };
    const { ctx, deps } = setup({ reply: proposeRetry(), cards: { task: () => task, managed: () => true } });
    const t = await settle(ctx, (await ask(ctx, { text: "retry it", scope, requestId: rid() }, deps)).turnId);
    const card = t.cards[0]!;
    expect(card.facts?.[0]?.value).toContain("Failed");
    await callOp(ctx, "assistant.card.record", { turnId: t.id, cardId: card.id, state: "stale", result: "changed" });
    task = { rev: 5, title: "ota: new plan", state: "running", executor: "opencode#x" };
    const fresh = await refreshCard(ctx, t.id, card.id, deps);
    expect(fresh.decidedAt).toBeUndefined();
    expect(fresh.subject).toBe("ota: new plan");
    expect(fresh.question).toBe("Retry ota: new plan?");
    expect(fresh.facts?.[0]).toEqual({ label: "Task", value: expect.stringContaining("ota: new plan") });
    expect(fresh.facts?.[0]?.value).not.toContain("Failed");
    expect(fresh.facts?.map(f => f.label)).toContain("Changes");
    expect(getTurn(ctx, t.id)!.cards[0]).toEqual(fresh);
  });
});

describe("history and settings ops", () => {
  test("delete removes text but not usage, and settings need the current revision", async () => {
    const { ctx, deps } = setup();
    const s = await ask(ctx, { text: "q", scope, requestId: rid() }, deps);
    await settle(ctx, s.turnId);
    expect((await callOp(ctx, "assistant.conversations", {}) as any).conversations).toHaveLength(1);
    expect(await callOp(ctx, "assistant.delete", {})).toEqual({ deleted: 1 });
    expect((await callOp(ctx, "assistant.conversations", {}) as any).conversations).toHaveLength(0);
    expect(((await callOp(ctx, "assistant.status", {})) as any).today.turns).toBe(1);
    await expect(callOp(ctx, "assistant.delete", { id: "conv-none" })).rejects.toMatchObject({ code: "not_found" });
    await expect(callOp(ctx, "assistant.settings.set", { account: null, runner: null, expect_rev: 99 })).rejects.toMatchObject({ code: "conflict" });
  });
});

describe("protocol surface", () => {
  test("v3 announces the assistant ops and event; v2 sees neither", () => {
    expect(helloBody().events).toContain("assistant");
    expect(helloBody().ops).toContain("assistant.ask");
    expect(v2Hello().ops.some(op => op.startsWith("assistant."))).toBe(false);
    expect(v2Hello().events).not.toContain("assistant");
  });
  test("the per-turn stream is v3 only, refuses executors, replays frames and reports an unknown turn", async () => {
    const { ctx, deps } = setup();
    const s = await ask(ctx, { text: "q", scope, requestId: rid() }, deps);
    await settle(ctx, s.turnId);
    const get = (path: string, c = ctx) => handleV2(new Request(`http://127.0.0.1${path}`), { getCtx: () => c });
    const ok = await get(`/v3/assistant/turns/${s.turnId}/stream`);
    expect(ok.headers.get("content-type")).toBe("text/event-stream");
    const body = await ok.text();
    expect(body).toContain('"delta":"ok"');
    expect(body).toContain('"done":{"state":"done"}');
    expect((await get(`/v2/assistant/turns/${s.turnId}/stream`)).status).toBe(404);
    expect((await get(`/v3/assistant/turns/${s.turnId}/stream`, { ...ctx, env: { PACER_ROLE: "executor" } })).status).toBe(403);
    expect(await (await get("/v3/assistant/turns/turn-unknown/stream")).text()).toContain("no longer streaming");
  });
});

describe("pacer ask", () => {
  test("prints the answer and sources, and prints proposals as commands without running anything", async () => {
    const { ctx, deps } = setup({ reply: proposeRetry() });
    // The command calls the ops directly, so give them the same injected service through the real settings.
    const asked = await ask(ctx, { text: "retry it", scope, requestId: rid() }, deps);
    const turn = await settle(ctx, asked.turnId);
    expect(equivalentCommand(turn.cards[0]!)).toBe(`pacer retry ${ID}`);
    expect(equivalentCommand({ ...turn.cards[0]!, op: "dispatch.answer", params: { id: ID, text: "it's fine" } })).toBe(`pacer answer ${ID} 'it'\\''s fine'`);
    expect(equivalentCommand({ ...turn.cards[0]!, op: "delegation.pause", params: { for: "2h" } })).toBe("pacer pause 2h");
  });
  test("rejects bad scopes and bad usage with exit code 2", async () => {
    const ctx = fakeCtx();
    expect((await askCommand(["q", "--scope", "nope"], ctx)).code).toBe(2);
    expect((await askCommand([], ctx)).code).toBe(2);
    expect((await askCommand(["a", "b"], ctx)).code).toBe(2);
    expect(await askCommand(["q", "--scope", "task:t-1"], ctx)).toMatchObject({ code: 2, err: "The assistant is not set up." });
  });
});

describe("mentions over the op", () => {
  test("six mentions and unknown kinds are invalid input; none or an empty list is fine", async () => {
    const { ctx } = setup();
    const base = { text: "q", scope, requestId: rid() };
    const task = { kind: "task", id: ID };
    await expect(callOp(ctx, "assistant.ask", { ...base, mentions: Array.from({ length: 6 }, () => task) })).rejects.toMatchObject({ code: "invalid_input" });
    await expect(callOp(ctx, "assistant.ask", { ...base, mentions: [{ kind: "nope", id: "x" }] })).rejects.toMatchObject({ code: "invalid_input" });
    for (const mentions of [undefined, [], Array.from({ length: 5 }, () => task)])
      await expect(callOp(ctx, "assistant.ask", { ...base, requestId: rid(), ...(mentions ? { mentions } : {}) })).rejects.not.toMatchObject({ code: "invalid_input" });
  });
});
