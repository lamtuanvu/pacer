import { describe, expect, test } from "bun:test";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { callOp } from "../src/api/ops";
import { ask, saveSettings, type AssistantDeps } from "../src/assistant/service";
import { summarise } from "../src/assistant/summarise";
import { assistantDatabase, conversationHome, conversationTurns, forkConversation, getTurn, listConversations, readSettings, readSummary, startTurn, writeAccountModels, writeSettings } from "../src/assistant/store";
import type { Strategy } from "../src/config/strategy";
import type { Status } from "../src/engine/status";
import { fakeCtx } from "./helpers";

// Where a chat runs: the account, backend and model the assistant is set to, and the one a chat stays on.

const scope = { kind: "dispatch" as const, days: 7 };
const usage = { input: 10, output: 5, coverage: "measured" as const };
type Ctx = ReturnType<typeof fakeCtx>;
const endpoint = { kind: "endpoint", model: null, connection: { api: "openai-compatible", base_url: "http://x/v1", key: "none", models: [{ id: "m1", name: "One" }, { id: "m2" }] } };
function setup() {
  const ctx = fakeCtx();
  for (const dir of ["claude-work", "codex-work"]) mkdirSync(join(ctx.home, dir), { recursive: true, mode: 0o700 });
  const strategy = () => ({
    planner: { agent: "claude-code", account: "claude" },
    accounts: {
      ep: endpoint, other: endpoint,
      work: { kind: "claude", source: "pacer", home: join(ctx.home, "claude-work"), model: "claude-opus-5-5", name: "work" },
      flagged: { kind: "claude", source: "pacer", home: join(ctx.home, "claude-work"), model: "--dangerous", name: "flagged" },
      odd: { kind: "claude", source: "pacer", home: join(ctx.home, "claude-work"), model: "vertex/claude@20260101:[x]", name: "odd" },
      bare: { kind: "claude", source: "pacer", home: join(ctx.home, "claude-work"), model: null, name: "bare" },
    },
    runners: { r: { id: "claude-code#work", account: "work", model: "claude-haiku-5" }, e: { id: "opencode#ep", account: "ep", model: "m9" } }, dispatch: { reservePct: 0 },
  }) as unknown as Strategy;
  const calls: any[] = [];
  const deps: AssistantDeps = {
    strategy, status: async () => ({ mode: "normal", planner: "claude-code", accounts: [] }) as unknown as Status,
    keys: async () => [], read: async () => ({ counts: {} }), cards: { task: () => null },
    reply: async (_c, params) => { calls.push(params); return { message: "ok", usage }; },
  };
  const set = (patch: Partial<Parameters<typeof saveSettings>[1]>) => saveSettings(ctx, { runner: null, account: "ep", ...patch, expect_rev: readSettings(ctx).rev }, deps);
  const say = async (conversationId?: string, more: object = {}) => {
    const s = await ask(ctx, { text: "q", scope, requestId: crypto.randomUUID(), ...(conversationId ? { conversationId } : {}), ...more }, deps);
    for (let i = 0; i < 400 && getTurn(ctx, s.turnId)!.state === "running"; i++) await Bun.sleep(5);
    await Bun.sleep(1);
    return s;
  };
  return { ctx, deps, set, say, calls };
}
const refusal = async (work: () => unknown) => { try { await work(); } catch (e) { return e as { code: string; message: string; hint?: string }; } throw new Error("not refused"); };

describe("the model", () => {
  test("round-trips, is used for a turn, and null returns to the account's own", async () => {
    const { ctx, set, say, calls } = setup();
    expect(set({}).model).toBeNull();
    expect(set({ model: "m2" }).model).toBe("m2");
    expect(readSettings(ctx).model).toBe("m2");
    await say();
    expect(set({ model: null }).model).toBeNull();
    await say();
    expect(calls.map(c => c.model)).toEqual(["m2", "m9"]);
  });
  test("a save without it keeps it, and choosing another account, backend or runner drops it", () => {
    const { set } = setup();
    set({ model: "m2" });
    expect(set({ limits: { turnsPerDay: 9 } }).model).toBe("m2");
    expect(set({ runner: "opencode#ep" }).model).toBeNull();
    set({ model: "m2" });
    expect(set({ account: "other" }).model).toBeNull();
    set({ model: "m2" });
    expect(set({ account: "work", backend: "executor" }).model).toBeNull();
  });
  test("an unknown model of an agent that reports its list is refused, with the list in the hint", async () => {
    const { ctx, set } = setup();
    const on = { account: "work", backend: "executor" as const };
    // Nothing reported yet: what is configured for the account is still a choice.
    expect(set({ ...on, model: "claude-opus-5-5" }).model).toBe("claude-opus-5-5");
    expect(set({ ...on, model: "claude-haiku-5" }).model).toBe("claude-haiku-5");
    writeAccountModels(ctx, "work", "claude-code", [{ id: "opus[1m]", name: "Opus" }]);
    expect(set({ ...on, model: "opus[1m]" }).model).toBe("opus[1m]");
    const before = readSettings(ctx);
    const error = await refusal(() => set({ ...on, model: "gpt-9" }));
    expect(error).toMatchObject({ code: "invalid_input", message: "work does not offer that model.", hint: "Choose one of: opus[1m], claude-opus-5-5, claude-haiku-5." });
    expect(readSettings(ctx)).toEqual(before);
    // The list is the account's own CLI's, never another's.
    writeAccountModels(ctx, "work", "codex", [{ id: "gpt-9", name: "GPT" }]);
    expect((await refusal(() => set({ ...on, model: "gpt-9" }))).code).toBe("invalid_input");
    expect(await refusal(() => set({ ...on, account: "bare", model: "opus" }))).toMatchObject({ hint: "Its models are listed after its first answer." });
  });
  test("is never a flag or a second argument, even when it is what the account is configured with", async () => {
    const { set } = setup();
    for (const model of ["--dangerous", "-m", "opus --x", "opus\n--x", " opus"]) expect((await refusal(() => set({ account: "flagged", backend: "executor", model }))).code).toBe("invalid_input");
  });
  test("a configured or runner model is accepted with any argument-safe id", async () => {
    const { ctx, set } = setup(), on = { account: "odd", backend: "executor" as const };
    expect(set({ ...on, model: "vertex/claude@20260101:[x]" }).model).toBe("vertex/claude@20260101:[x]");
    // A model the CLI reports keeps the stricter pattern.
    writeAccountModels(ctx, "odd", "claude-code", [{ id: "reported@1", name: "x" }]);
    expect((await refusal(() => set({ ...on, model: "reported@1" }))).code).toBe("invalid_input");
  });
  test("an unknown model of an endpoint is refused, and a model needs an account", async () => {
    const { set } = setup();
    expect(await refusal(() => set({ model: "nope" }))).toMatchObject({ code: "invalid_input", hint: "Choose one of: m1, m2." });
    expect(set({ model: "m9" }).model).toBe("m9");
    expect((await refusal(() => set({ account: null, model: "m1" }))).code).toBe("invalid_input");
  });
});

test("a partial save through the op keeps every other limit and retention", async () => {
  const ctx = fakeCtx(), save = (patch: object) => callOp(ctx, "assistant.settings.set", { runner: null, account: null, expect_rev: readSettings(ctx).rev, ...patch });
  await save({ limits: { maxToolRounds: 2, turnsPerDay: 7, deadlineMs: 5000 }, retention: { days: 9, conversations: 5 } });
  await save({ limits: { turnsPerDay: 8 }, retention: { days: 10 } });
  expect(readSettings(ctx)).toMatchObject({ limits: { maxInputTokens: 32_000, maxToolRounds: 2, turnsPerDay: 8, deadlineMs: 5000 }, retention: { days: 10, conversations: 5 } });
});

describe("a save of some fields", () => {
  test("leaves where the assistant runs, its runner and its model alone", () => {
    const { ctx, deps, set } = setup();
    set({ runner: "e" }); set({ runner: "e", model: "m2" });
    const save = (patch: object) => saveSettings(ctx, { ...patch, expect_rev: readSettings(ctx).rev }, deps);
    expect(save({ limits: { turnsPerDay: 9 } })).toMatchObject({ account: "ep", backend: "pacer", runner: "e", model: "m2", limits: { turnsPerDay: 9 } });
    expect(save({ model: "m1" })).toMatchObject({ account: "ep", runner: "e", model: "m1" });
    expect(save({ runner: null })).toMatchObject({ account: "ep", runner: null, model: null });
    // A runner belongs to its account: another account does not inherit it.
    save({ runner: "e" });
    expect(save({ account: "other" })).toMatchObject({ account: "other", runner: null });
    expect(save({ account: null })).toMatchObject({ account: null });
  });
  test("is refused when the settings moved on, and checks the account it changes something about", async () => {
    const { ctx, deps, set } = setup();
    const { rev } = set({});
    set({ account: "other" });
    expect(await refusal(() => saveSettings(ctx, { limits: { turnsPerDay: 9 }, expect_rev: rev }, deps))).toMatchObject({ code: "conflict" });
    const now = () => readSettings(ctx).rev;
    expect((await refusal(() => saveSettings(ctx, { backend: "executor", expect_rev: now() }, { ...deps, strategy: () => ({ ...deps.strategy!(ctx), accounts: {} }) }))).code).toBe("invalid_input");
    // A limit can be changed even when the account is gone.
    expect(saveSettings(ctx, { limits: { turnsPerDay: 9 }, expect_rev: now() }, { ...deps, strategy: () => ({ ...deps.strategy!(ctx), accounts: {} }) })).toMatchObject({ account: "other", limits: { turnsPerDay: 9 } });
    set({ account: null });
    expect((await refusal(() => saveSettings(ctx, { model: "m1", expect_rev: now() }, deps))).code).toBe("invalid_input");
  });
});

describe("a chat stays where it started", () => {
  test("it records its account and backend, and a question after the settings changed is refused until they change back", async () => {
    const { ctx, set, say } = setup();
    set({});
    const { conversationId } = await say();
    expect(conversationHome(ctx, conversationId)).toEqual({ account: "ep", backend: "pacer" });
    expect(listConversations(ctx)[0]).toMatchObject({ account: "ep", backend: "pacer" });
    set({ account: "other" });
    expect(await refusal(() => say(conversationId))).toMatchObject({ code: "not_allowed", message: "This chat runs on ep · pacer's agent, and the assistant now answers on other · pacer's agent. Start a new chat to ask there.", hint: "Or choose ep · pacer's agent again in Settings › Assistant." });
    expect(conversationTurns(ctx, conversationId)).toHaveLength(1);
    // The refusal leaves the slot free: a new chat runs, and so does the old one once the account is back.
    await say();
    set({ account: "ep" });
    await say(conversationId);
    expect(conversationTurns(ctx, conversationId)).toHaveLength(2);
  });
  test("the same account on another backend is another place", async () => {
    const { ctx, set, say } = setup();
    set({});
    const { conversationId } = await say();
    assistantDatabase(ctx).query("UPDATE assistant_conversations SET backend='executor' WHERE id=?").run(conversationId);
    expect((await refusal(() => say(conversationId))).message).toStartWith("This chat runs on ep");
  });
  test("a chat from before this was recorded goes by its newest turn's account, on any backend, and is recorded then", async () => {
    const { ctx, set, say } = setup();
    set({});
    const old = startTurn(ctx, { question: "old", scope, account: "ep" });
    assistantDatabase(ctx).run("UPDATE assistant_turns SET state='done',answer='a'");
    assistantDatabase(ctx).run("UPDATE assistant_conversations SET account=NULL,backend=NULL");
    expect(conversationHome(ctx, old.conversationId)).toEqual({ account: "ep", backend: null });
    set({ account: "other" });
    expect((await refusal(() => say(old.conversationId))).message).toStartWith("This chat runs on ep, and");
    set({ account: "ep" });
    await say(old.conversationId);
    expect(conversationHome(ctx, old.conversationId)).toEqual({ account: "ep", backend: "pacer" });
    // A chat whose turns name no account at all is not held anywhere.
    const blank = startTurn(ctx, { question: "blank", scope, account: null });
    assistantDatabase(ctx).query("UPDATE assistant_turns SET state='done' WHERE id=?").run(blank.turnId);
    await say(blank.conversationId);
    expect(conversationHome(ctx, blank.conversationId)).toEqual({ account: "ep", backend: "pacer" });
  });
  test("a chat whose account was removed is not told to choose it again", async () => {
    const { ctx, deps, set, say } = setup();
    set({});
    const { conversationId } = await say();
    set({ account: "other" });
    const { ep: _gone, ...accounts } = deps.strategy!(ctx).accounts;
    const error = await refusal(() => ask(ctx, { text: "q", scope, conversationId, requestId: crypto.randomUUID() }, { ...deps, strategy: () => ({ ...deps.strategy!(ctx), accounts }) }));
    expect(error).toMatchObject({ code: "not_allowed", hint: "That account is no longer set up." });
  });
  test("the conversation says whether it has a summary to take along", async () => {
    const { ctx, deps, set, say } = setup();
    set({});
    const { conversationId: id } = await say();
    expect(await callOp(ctx, "assistant.conversation", { id })).toMatchObject({ summarised: false });
    await summarise(ctx, id, deps);
    expect(await callOp(ctx, "assistant.conversation", { id })).toMatchObject({ summarised: true });
  });
  test("a fork runs where its original does", async () => {
    const { ctx, set, say } = setup();
    set({});
    const copy = forkConversation(ctx, (await say()).conversationId).conversationId;
    expect(conversationHome(ctx, copy)).toEqual({ account: "ep", backend: "pacer" });
    set({ account: "other" });
    expect((await refusal(() => say(copy))).code).toBe("not_allowed");
  });
  test("a summary runs only where the chat does, account and backend", async () => {
    const { ctx, deps, set, say, calls } = setup();
    set({});
    const { conversationId } = await say();
    assistantDatabase(ctx).query("UPDATE assistant_conversations SET backend='executor' WHERE id=?").run(conversationId);
    expect(await summarise(ctx, conversationId, deps)).toMatchObject({ summarised: false, reason: expect.stringMatching(/^This chat runs on ep/) });
    expect(calls).toHaveLength(1);
    assistantDatabase(ctx).query("UPDATE assistant_conversations SET backend='pacer' WHERE id=?").run(conversationId);
    expect(await summarise(ctx, conversationId, deps)).toEqual({ summarised: true });
  });
  test("switching: summarise there, change the settings, then a new chat starts from the summary and the old one is as it was", async () => {
    const { ctx, deps, set, say } = setup();
    set({});
    const old = await say();
    await summarise(ctx, old.conversationId, deps);
    set({ account: "other" });
    const next = await say(undefined, { seedFrom: old.conversationId });
    expect(readSummary(ctx, next.conversationId)?.text).toBe("ok");
    expect(conversationHome(ctx, next.conversationId)).toEqual({ account: "other", backend: "pacer" });
    expect(conversationHome(ctx, old.conversationId)).toEqual({ account: "ep", backend: "pacer" });
    expect(conversationTurns(ctx, old.conversationId)).toHaveLength(1);
  });
});

test("a store from before these columns gains them", () => {
  const ctx = fakeCtx();
  const db = assistantDatabase(ctx);
  writeSettings(ctx, { runner: null, account: "ep", expect_rev: 1 });
  for (const [table, column] of [["assistant_settings", "model"], ["assistant_conversations", "account"], ["assistant_conversations", "backend"]]) db.run(`ALTER TABLE ${table} DROP COLUMN ${column}`);
  expect(readSettings(ctx)).toMatchObject({ account: "ep", model: null });
  expect(listConversations(ctx)).toEqual([]);
});
