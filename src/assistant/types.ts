import { assistantLimitsSchema, retentionSchema, scopeSchema } from "@pacer/protocol-schema/client/params/assistant-types";
export { assistantLimitsSchema, backendSchema, retentionSchema, scopeSchema } from "@pacer/protocol-schema/client/params/assistant-types";
import { z } from "zod";
import { type AssistantBackend } from "../plugins/protocol";

export { type AssistantBackend };

export type AssistantLimits = z.infer<typeof assistantLimitsSchema>;

export type AssistantRetention = z.infer<typeof retentionSchema>;

export type { ActionCard, AssistantSettings, AssistantScope, TurnView } from "@pacer/view-model/wire/assistant";
import type { ActionCard, AssistantSettings, AssistantScope, TurnView } from "@pacer/view-model/wire/assistant";

export type Coverage = "measured" | "partial" | "unknown";
export interface AssistantUsage { input: number; output: number; cacheRead?: number; cacheWrite?: number; coverage: Coverage }

export interface ProposedCall { id: string; name: string; arguments: Record<string, unknown> }

export const ACTION_OPS = ["dispatch.retry", "task.retry", "dispatch.stop", "task.stop", "dispatch.answer", "task.answer", "delegation.pause", "delegation.resume", "dispatch.submit"] as const;
export type ActionOp = (typeof ACTION_OPS)[number];

export interface Citation { label: string; href: string }
export interface ConversationView { id: string; title: string; updatedAt: number; turns: number }
