import { z } from "zod";
import type { JournalItem } from "./journal";
import { ASSISTANT_BACKENDS, type AssistantBackend } from "../plugins/protocol";

export { type AssistantBackend };
/** Which backend answers: pacer's own agent, or an executor in ask mode. Absent settings read as `pacer`. */
export const backendSchema = z.enum(ASSISTANT_BACKENDS);

const limit = {
  maxInputTokens: z.number().int().min(1000).max(200_000),
  maxOutputTokens: z.number().int().min(100).max(32_000),
  maxToolRounds: z.number().int().min(0).max(6),
  turnsPerDay: z.number().int().min(1).max(1000),
  deadlineMs: z.number().int().min(1000).max(120_000),
};
/** Limits the host enforces on every turn. All are configurable within these bounds. */
export const assistantLimitsSchema = z.object({
  maxInputTokens: limit.maxInputTokens.default(32_000),
  maxOutputTokens: limit.maxOutputTokens.default(8_000),
  maxToolRounds: limit.maxToolRounds.default(6),
  turnsPerDay: limit.turnsPerDay.default(50),
  deadlineMs: limit.deadlineMs.default(120_000),
});
/** A change of some limits. Not `assistantLimitsSchema.partial()`: that fills every absent limit with its default and so resets it. */
export const limitsPatchSchema = z.object(limit).partial();
export type AssistantLimits = z.infer<typeof assistantLimitsSchema>;

const kept = { days: z.number().int().min(1).max(365), conversations: z.number().int().min(1).max(1000) };
export const retentionSchema = z.object({ days: kept.days.default(30), conversations: kept.conversations.default(200) });
export const retentionPatchSchema = z.object(kept).partial();
export type AssistantRetention = z.infer<typeof retentionSchema>;

export interface AssistantSettings { runner: string | null; account: string | null; backend: AssistantBackend; /** The model chosen for this account; null leaves it to the account's runner, its configuration or its CLI. */ model: string | null; limits: AssistantLimits; retention: AssistantRetention; rev: number }

export const scopeSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("dispatch"), days: z.number().int().min(1).max(90).default(7) }),
  z.object({ kind: z.literal("task"), id: z.string().min(1).max(128) }),
  z.object({ kind: z.literal("repo"), repo: z.string().min(1).max(4096) }),
]);
export type AssistantScope = z.infer<typeof scopeSchema>;

/** Something the user pointed at with `@`: a task, an agent (executor account) or a repository. At most five per question. */
export const mentionSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("task"), id: z.string().min(1).max(128) }),
  z.object({ kind: z.literal("executor"), id: z.string().min(1).max(128) }),
  z.object({ kind: z.literal("repo"), repo: z.string().min(1).max(4096) }),
]);
export type Mention = z.infer<typeof mentionSchema>;
export const MAX_MENTIONS = 5;
/** Optional on the op, so a client that never heard of mentions still validates against the published schema; absent reads as none. */
export const mentionsSchema = z.array(mentionSchema).max(MAX_MENTIONS);

export type Coverage = "measured" | "partial" | "unknown";
export interface AssistantUsage { input: number; output: number; cacheRead?: number; cacheWrite?: number; coverage: Coverage }

export interface ProposedCall { id: string; name: string; arguments: Record<string, unknown> }

export const ACTION_OPS = ["dispatch.retry", "task.retry", "dispatch.stop", "task.stop", "dispatch.answer", "task.answer", "delegation.pause", "delegation.resume", "dispatch.submit"] as const;
export type ActionOp = (typeof ACTION_OPS)[number];

export interface ActionCard {
  id: string; op: ActionOp | "navigate"; params: Record<string, unknown>;
  /** Drawn by the host from the op and its params. Never model text. */
  title: string; summary: string;
  /** Free-text parameters shown editable on the card. */
  editable: { name: string; label: string; value: string }[];
  /** The assistant's own words, shown beneath the card and labelled as such. */
  why: string; href?: string;
  state: "pending" | "done" | "failed" | "dismissed" | "stale"; result?: string;
  /**
   * Drawn by the host from pacer's own records when the card is made, never from model text: the rows the prompt shows
   * (Task, Runs on, Changes), the question it asks, and the task it concerns. Absent on cards made before they existed,
   * and redrawn from the task as it is now when a stale card is refreshed. Each is one clipped line, redacted before clipping.
   */
  facts?: { label: string; value: string }[]; question?: string; subject?: string;
  /** When the user settled the card, in whole seconds. Set by the host when the decision is recorded. */
  decidedAt?: number;
}

export interface Citation { label: string; href: string }
export interface TurnView {
  id: string; conversationId: string; at: number; question: string; answer: string | null; state: "running" | "done" | "error" | "cancelled" | "refused";
  error: string | null; account: string | null; usage: AssistantUsage | null; cards: ActionCard[]; citations: Citation[]; scope: AssistantScope;
  /** The turn's journal, in `seq` order: always at least its question. */
  items: JournalItem[];
}
/** `account` and `backend` are where the chat runs; `running` is whether its newest turn is still being answered. */
export interface ConversationView { id: string; title: string; updatedAt: number; turns: number; /** A chat from before this was recorded goes by its newest turn's account; null when that names none. */ account: string | null; /** Null, meaning unknown, for a chat from before it was recorded. */ backend: AssistantBackend | null; running: boolean }
