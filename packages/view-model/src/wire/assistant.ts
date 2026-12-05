import type {
  AssistantLimits,
  AssistantRetention,
  AssistantScope,
} from "@pacer/protocol-schema/client/params/assistant-types";
import type { AssistantBackend } from "@pacer/protocol-schema/plugin/protocol";

export type { AssistantLimits, AssistantRetention, AssistantScope };

export interface AssistantSettings {
  runner: string | null;
  account: string | null;
  backend: AssistantBackend;
  limits: AssistantLimits;
  retention: AssistantRetention;
  rev: number;
}

export type Coverage = "measured" | "partial" | "unknown";

export interface AssistantUsage {
  input: number;
  output: number;
  cacheRead?: number;
  cacheWrite?: number;
  coverage: Coverage;
}

export const ACTION_OPS = [
  "dispatch.retry", "task.retry", "dispatch.stop", "task.stop", "dispatch.answer", "task.answer",
  "delegation.pause", "delegation.resume", "dispatch.submit",
] as const;

export type ActionOp = (typeof ACTION_OPS)[number];

export interface ActionCard {
  id: string;
  op: ActionOp | "navigate";
  params: Record<string, unknown>;
  title: string;
  summary: string;
  editable: { name: string; label: string; value: string }[];
  why: string;
  href?: string;
  state: "pending" | "done" | "failed" | "dismissed" | "stale";
  result?: string;
}

export interface Citation { label: string; href: string }

export interface TurnView {
  id: string;
  conversationId: string;
  at: number;
  question: string;
  answer: string | null;
  state: "running" | "done" | "error" | "cancelled" | "refused";
  error: string | null;
  account: string | null;
  usage: AssistantUsage | null;
  cards: ActionCard[];
  citations: Citation[];
  scope: AssistantScope;
}