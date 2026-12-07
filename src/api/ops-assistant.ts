import { z } from "zod";
import { CoreError } from "../core/errors";
import type { OpDef } from "./ops";
import { backendSchema, limitsPatchSchema, mentionsSchema, retentionPatchSchema, scopeSchema } from "../assistant/types";

const id = z.string().min(1).max(128);
const op = <P extends z.ZodTypeAny>(definition: OpDef<P>) => definition as unknown as OpDef;
const svc = () => import("../assistant/service");
const store = () => import("../assistant/store");

/** Client protocol v3 assistant ops (additive). Executor sessions get not_allowed for all of them (caller policy). */
export const assistantOps: Record<string, OpDef> = {
  "assistant.status": op({ description: "Whether the assistant is available, which account answers, why not when it is not, its limits and today's use.", params: z.object({}), handler: async ctx => (await svc()).assistantStatus(ctx) }),
  "assistant.ask": op({ description: "Ask the assistant one question, optionally pointing at up to five tasks, agents or repositories with `mentions`. `seedFrom` starts a new chat with that chat's summary. The answer streams from /v3/assistant/turns/<turnId>/stream; nothing runs until the user confirms a proposed action.",
    params: z.object({ conversationId: id.optional(), seedFrom: id.optional(), text: z.string().min(1).max(4000), scope: scopeSchema, mentions: mentionsSchema.optional(), requestId: id }),
    handler: async (ctx, p) => (await svc()).ask(ctx, p) }),
  "assistant.cancel": op({ description: "Cancel a turn that is still being answered or, with a conversation's id as `turnId`, the summary being written of it.", params: z.object({ turnId: id }), handler: async (ctx, p) => (await svc()).cancel(ctx, p.turnId) }),
  "assistant.summarise": op({ description: "Summarise a conversation's answered turns to free context: one turn without tools on the account it ran on, counted like any turn. Later questions send the summary in place of those turns, which stay listed. Returns `{summarised}`, with the reason when it did not; the conversation is then unchanged.", params: z.object({ id }),
    handler: async (ctx, p) => (await import("../assistant/summarise")).summarise(ctx, p.id) }),
  "assistant.conversations": op({ description: "A page of assistant conversations, newest first, each with the account and backend it runs on and whether a turn is still running.", params: z.object({ before: z.number().optional(), limit: z.number().int().min(1).max(100).optional() }),
    handler: async (ctx, p) => ({ conversations: (await svc()).listHistory(ctx, p) }) }),
  "assistant.conversation": op({ description: "The turns of one conversation, with action cards and their outcomes, its last context figure (`{used,max,estimated}`, or null) and whether it has a summary (`summarised`).", params: z.object({ id }), handler: async (ctx, p) => {
    const db = await store();
    // The turns first: an unknown conversation is refused there. The figure is the last one the chat showed, or null.
    const turns = db.conversationTurns(ctx, p.id);
    return { id: p.id, turns, context: db.readConversationContext(ctx, p.id), summarised: !!db.readSummary(ctx, p.id) };
  } }),
  "assistant.turn": op({ description: "One turn, for reading its final state after a stream ends.", params: z.object({ turnId: id }), handler: async (ctx, p) => {
    const turn = (await store()).getTurn(ctx, p.turnId);
    if (!turn) throw new CoreError("not_found", "Unknown turn.");
    return turn;
  } }),
  "assistant.delete": op({ description: "Delete one conversation, or every conversation without an id. Usage figures stay, without the text.", params: z.object({ id: id.optional() }), handler: async (ctx, p) => (await svc()).deleteConversations(ctx, p.id) }),
  "assistant.fork": op({ description: "Copy a conversation into a new one titled \"<title> (copy)\", up to and including one turn when given. The copy has the turns and their journal under new ids, and no backend session, usage, running turn or card still waiting for an answer. It runs where the original does, and keeps its summary when every turn the summary stands in for is copied.", params: z.object({ id, uptoTurnId: id.optional() }),
    handler: async (ctx, p) => (await store()).forkConversation(ctx, p.id, p.uptoTurnId) }),
  "assistant.settings.get": op({ description: "The assistant's account, backend, model, limits and retention, with a revision for assistant.settings.set.", params: z.object({}), handler: async ctx => (await store()).readSettings(ctx) }),
  "assistant.settings.set": op({ description: "Choose the account and backend the assistant answers on, its model, and its limits and retention. Needs the current revision. An absent field keeps its value, except a `runner` when the account changes. `model` is one the account offers, or null for its default; absent keeps it unless the account, backend or runner changes. A chat stays where it started: after a change, ask in a new one.",
    params: z.object({ runner: z.string().min(1).max(128).nullable().optional(), account: z.string().min(1).max(64).nullable().optional(), limits: limitsPatchSchema.optional(), retention: retentionPatchSchema.optional(), expect_rev: z.number().int().positive(), backend: backendSchema.optional(), model: z.string().min(1).max(100).nullable().optional() }),
    handler: async (ctx, p) => (await svc()).saveSettings(ctx, p) }),
  "assistant.selftest": op({ description: "Run the fail-closed ask-mode check for one account the executor backend drives: canary turns in ask mode must attempt and be denied a shell command, a file read outside the run directory and a URL fetch, on a first and a resumed turn. Records the result for that account and the installed CLI version. Runs the agent CLI and spends the account's tokens.", params: z.object({ account: z.string().min(1).max(64) }).strict(), handler: async (ctx, p) => (await svc()).selfTest(ctx, p.account) }),
  "assistant.candidates": op({ description: "Endpoint accounts the assistant could run on, each with the backend it answers on, whether it is available and why not, and what the assistant is allowed to read.", params: z.object({}), handler: async ctx => { const m = await svc(); return { accounts: m.candidates(ctx), reads: m.READS_SUMMARY }; } }),
  "assistant.card.record": op({ description: "Record the user's decision and the outcome on an action card in the conversation. The app runs the proposed op itself.", params: z.object({ turnId: id, cardId: id, state: z.enum(["done", "failed", "dismissed", "stale"]), result: z.string().max(500).optional() }),
    handler: async (ctx, p) => (await svc()).updateCard(ctx, p.turnId, p.cardId, { state: p.state, ...(p.result !== undefined ? { result: p.result } : {}), decidedAt: p.state === "stale" ? undefined : Math.floor(ctx.now) }) }),
  "assistant.card.refresh": op({ description: "Rebuild a card whose task changed, with the task's current revision.", params: z.object({ turnId: id, cardId: id }), handler: async (ctx, p) => (await svc()).refreshCard(ctx, p.turnId, p.cardId) }),
  "assistant.tool": op({
    description: "Run one assistant tool for the turn in progress: the host's read pipeline (permitted op, parameter parsing, scope, projection, redaction and size cap), with propose_action becoming a card and its result as delimited data. The turn's assistant grant is the only caller, only while it is live and only for its own turnId; it shares one tool-round budget with capability.assistant.tool, and a call after the turn has ended is refused.",
    params: z.object({ turnId: id, name: z.string().min(1).max(64), params: z.record(z.string(), z.unknown()).optional() }),
    handler: async (ctx, p) => {
      const { assistantTurnById } = await import("../assistant/turn-tools");
      const turn = assistantTurnById(p.turnId);
      if (!turn) throw new CoreError("not_allowed", "That assistant turn has ended; its tools are closed.");
      const { runAssistantTool } = await import("../assistant/service");
      const out = await runAssistantTool(ctx, { id: p.turnId, name: p.name, arguments: p.params ?? {} },
        { read: turn.read, scope: turn.scope, redactor: turn.redactor, cards: turn.cards, state: turn.state });
      return { name: p.name, content: out.content, ok: out.ok };
    },
  }),
};
