import { OP_SCHEMAS } from "@pacer/protocol-schema/client/ops";
import { z } from "zod";
import { CoreError } from "../core/errors";
import type { OpDef } from "./ops";


const op = <P extends z.ZodTypeAny>(definition: OpDef<P>) => definition as unknown as OpDef;
const svc = () => import("../assistant/service");
const store = () => import("../assistant/store");

/** Client protocol v3 assistant ops (additive). Executor sessions get not_allowed for all of them (caller policy). */
export const assistantOps: Record<string, OpDef> = {
  "assistant.status": op({ ...OP_SCHEMAS["assistant.status"], handler: async ctx => (await svc()).assistantStatus(ctx) }),
  "assistant.ask": op({ ...OP_SCHEMAS["assistant.ask"], handler: async (ctx, p) => (await svc()).ask(ctx, p) }),
  "assistant.cancel": op({ ...OP_SCHEMAS["assistant.cancel"], handler: async (ctx, p) => (await svc()).cancel(ctx, p.turnId) }),
  "assistant.conversations": op({ ...OP_SCHEMAS["assistant.conversations"], handler: async (ctx, p) => ({ conversations: (await svc()).listHistory(ctx, p) }) }),
  "assistant.conversation": op({ ...OP_SCHEMAS["assistant.conversation"], handler: async (ctx, p) => ({ id: p.id, turns: (await store()).conversationTurns(ctx, p.id) }) }),
  "assistant.turn": op({ ...OP_SCHEMAS["assistant.turn"], handler: async (ctx, p) => {
    const turn = (await store()).getTurn(ctx, p.turnId);
    if (!turn) throw new CoreError("not_found", "Unknown turn.");
    return turn;
  } }),
  "assistant.delete": op({ ...OP_SCHEMAS["assistant.delete"], handler: async (ctx, p) => (await svc()).deleteConversations(ctx, p.id) }),
  "assistant.settings.get": op({ ...OP_SCHEMAS["assistant.settings.get"], handler: async ctx => (await store()).readSettings(ctx) }),
  "assistant.settings.set": op({ ...OP_SCHEMAS["assistant.settings.set"], handler: async (ctx, p) => (await svc()).saveSettings(ctx, p) }),
  "assistant.selftest": op({ ...OP_SCHEMAS["assistant.selftest"], handler: async (ctx, p) => (await svc()).selfTest(ctx, p.account) }),
  "assistant.candidates": op({ ...OP_SCHEMAS["assistant.candidates"], handler: async ctx => { const m = await svc(); return { accounts: m.candidates(ctx), reads: m.READS_SUMMARY }; } }),
  "assistant.card.record": op({ ...OP_SCHEMAS["assistant.card.record"], handler: async (ctx, p) => (await svc()).updateCard(ctx, p.turnId, p.cardId, { state: p.state, ...(p.result !== undefined ? { result: p.result } : {}) }) }),
  "assistant.card.refresh": op({ ...OP_SCHEMAS["assistant.card.refresh"], handler: async (ctx, p) => (await svc()).refreshCard(ctx, p.turnId, p.cardId) }),
  "assistant.tool": op({ ...OP_SCHEMAS["assistant.tool"], handler: async (ctx, p) => {
      const { assistantTurnById } = await import("../assistant/turn-tools");
      const turn = assistantTurnById(p.turnId);
      if (!turn) throw new CoreError("not_allowed", "That assistant turn has ended; its tools are closed.");
      const { runAssistantTool } = await import("../assistant/service");
      const out = await runAssistantTool(ctx, { id: p.turnId, name: p.name, arguments: p.params ?? {} },
        { read: turn.read, scope: turn.scope, redactor: turn.redactor, cards: turn.cards, state: turn.state });
      return { name: p.name, content: out.content, ok: out.ok };
    } }),
};
