import type {
  AssistantLimits,
  Mention,
  AssistantRetention,
  AssistantScope,
} from "@pacer/protocol-schema/client/params/assistant-types";
import type { AssistantBackend } from "@pacer/protocol-schema/plugin/protocol";

export type { AssistantLimits, AssistantRetention, AssistantScope, Mention };

export interface AssistantSettings {
  runner: string | null;
  account: string | null;
  backend: AssistantBackend;
  /** The model chosen for this account; null leaves it to the account's runner, its configuration or its CLI. */
  model: string | null;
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
  /**
   * Drawn by the host from pacer's own records when the card is made, never from model text: the rows the prompt shows
   * (Task, Runs on, Changes), the question it asks, and the task it concerns. Absent on cards made before they existed,
   * and redrawn from the task as it is now when a stale card is refreshed. Each is one clipped line, redacted before clipping.
   */
  facts?: { label: string; value: string }[];
  question?: string;
  subject?: string;
  /** When the user settled the card, in whole seconds. Set by the host when the decision is recorded. */
  decidedAt?: number;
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
  /** The turn's journal, in `seq` order: always at least its question. */
  items: JournalItem[];
}

export type ToolCategory = "read" | "usage" | "route" | "activity" | "proposal" | "other";

interface JournalBase { id: string; turnId: string; seq: number; rev: number }
export type JournalItem =
  | (JournalBase & { kind: "question"; text: string })
  | (JournalBase & { kind: "tool"; name: string; category: ToolCategory; verb: string; target: string; state: "running" | "done" | "failed"; ms: number | null; output: string | null; truncated: boolean })
  | (JournalBase & { kind: "answer"; text: string; state: TurnView["state"] })
  | (JournalBase & { kind: "proposal"; cardId: string })
  | (JournalBase & { kind: "notice"; text: string });
export type ToolItem = Extract<JournalItem, { kind: "tool" }>;

/** `account` and `backend` are where the chat runs; `running` is whether its newest turn is still being answered. */
export interface ConversationView {
  id: string;
  title: string;
  updatedAt: number;
  turns: number;
  /** A chat from before this was recorded goes by its newest turn's account; null when that names none. */
  account: string | null;
  /** Null, meaning unknown, for a chat from before it was recorded. */
  backend: AssistantBackend | null;
  running: boolean;
}

/** The last context figure of a conversation. `estimated` marks a host estimate; a CLI's own figure is false. */
export interface ContextFigure { used: number; max: number; estimated: boolean }

export interface HarnessCapabilities {
  /** The agent called a pacer read tool in its ask-mode check, so turns may use tools. */
  liveTools: boolean;
  /** A stored session handle can continue the conversation. */
  resume: boolean;
  /** The harness reports context-window usage: `events.context` is called after the answer when the CLI gave a figure. */
  contextUsage: boolean;
  /** Where the model list comes from: `reported` means `run` returns the CLI's own list in `models`. */
  models: "reported" | "configured" | "none";
}
