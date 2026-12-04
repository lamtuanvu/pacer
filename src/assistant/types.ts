import { assistantLimitsSchema, retentionSchema, scopeSchema } from "@pacer/protocol-schema/client/params/assistant-types";
export { assistantLimitsSchema, backendSchema, retentionSchema, scopeSchema } from "@pacer/protocol-schema/client/params/assistant-types";
import { z } from "zod";
import { type AssistantBackend } from "../plugins/protocol";

export { type AssistantBackend };
/** Which backend answers: pacer's own agent, or an executor in ask mode. Absent settings read as `pacer`. */


/** Limits the host enforces on every turn. All are configurable within these bounds. */

export type AssistantLimits = z.infer<typeof assistantLimitsSchema>;


export type AssistantRetention = z.infer<typeof retentionSchema>;

export interface AssistantSettings { runner: string | null; account: string | null; backend: AssistantBackend; limits: AssistantLimits; retention: AssistantRetention; rev: number }


export type AssistantScope = z.infer<typeof scopeSchema>;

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
}

export interface Citation { label: string; href: string }
export interface TurnView {
  id: string; conversationId: string; at: number; question: string; answer: string | null; state: "running" | "done" | "error" | "cancelled" | "refused";
  error: string | null; account: string | null; usage: AssistantUsage | null; cards: ActionCard[]; citations: Citation[]; scope: AssistantScope;
}
export interface ConversationView { id: string; title: string; updatedAt: number; turns: number }
