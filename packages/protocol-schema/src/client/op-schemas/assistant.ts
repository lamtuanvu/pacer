// Operation schemas for src/api/ops-assistant (A1b). Verbatim from the registry; handlers stay in src.
import { schema, type OpSchema } from "./types";
import { assistantLimitsSchema, backendSchema, retentionSchema, scopeSchema } from "../params/assistant-types";
import { z } from "zod";

export const id = z.string().min(1).max(128);

export const assistantOps = {
  "assistant.status": schema({ description: "Whether the assistant is available, which account answers, why not when it is not, its limits and today's use.", params: z.object({}) }),
  "assistant.ask": schema({ description: "Ask the assistant one question. The answer streams from /v3/assistant/turns/<turnId>/stream; nothing runs until the user confirms a proposed action.", params: z.object({ conversationId: id.optional(), text: z.string().min(1).max(4000), scope: scopeSchema, requestId: id }) }),
  "assistant.cancel": schema({ description: "Cancel a turn that is still being answered.", params: z.object({ turnId: id }) }),
  "assistant.conversations": schema({ description: "A page of assistant conversations, newest first.", params: z.object({ before: z.number().optional(), limit: z.number().int().min(1).max(100).optional() }) }),
  "assistant.conversation": schema({ description: "The turns of one conversation, with action cards and their outcomes.", params: z.object({ id }) }),
  "assistant.turn": schema({ description: "One turn, for reading its final state after a stream ends.", params: z.object({ turnId: id }) }),
  "assistant.delete": schema({ description: "Delete one conversation, or every conversation without an id. Usage figures stay, without the text.", params: z.object({ id: id.optional() }) }),
  "assistant.settings.get": schema({ description: "The assistant's account, backend, limits and retention, with a revision for assistant.settings.set.", params: z.object({}) }),
  "assistant.settings.set": schema({ description: "Choose the account and backend the assistant answers on, and its limits and retention. Needs the current revision.", params: z.object({ runner: z.string().min(1).max(128).nullable(), account: z.string().min(1).max(64).nullable(), limits: assistantLimitsSchema.partial().optional(), retention: retentionSchema.partial().optional(), expect_rev: z.number().int().positive(), backend: backendSchema.optional() }) }),
  "assistant.selftest": schema({ description: "Run the fail-closed ask-mode check for one account the executor backend drives: canary turns in ask mode must attempt and be denied a shell command, a file read outside the run directory and a URL fetch, on a first and a resumed turn. Records the result for that account and the installed CLI version. Runs the agent CLI and spends the account's tokens.", params: z.object({ account: z.string().min(1).max(64) }).strict() }),
  "assistant.candidates": schema({ description: "Endpoint accounts the assistant could run on, each with the backend it answers on, whether it is available and why not, and what the assistant is allowed to read.", params: z.object({}) }),
  "assistant.card.record": schema({ description: "Record the user's decision and the outcome on an action card in the conversation. The app runs the proposed op itself.", params: z.object({ turnId: id, cardId: id, state: z.enum(["done", "failed", "dismissed", "stale"]), result: z.string().max(500).optional() }) }),
  "assistant.card.refresh": schema({ description: "Rebuild a card whose task changed, with the task's current revision.", params: z.object({ turnId: id, cardId: id }) }),
  "assistant.tool": schema({ description: "Run one assistant tool for the turn in progress: the host's read pipeline (permitted op, parameter parsing, scope, projection, redaction and size cap), with propose_action becoming a card and its result as delimited data. The turn's assistant grant is the only caller, only while it is live and only for its own turnId; it shares one tool-round budget with capability.assistant.tool, and a call after the turn has ended is refused.", params: z.object({ turnId: id, name: z.string().min(1).max(64), params: z.record(z.string(), z.unknown()).optional() }) }),
} as const satisfies Record<string, OpSchema>;
