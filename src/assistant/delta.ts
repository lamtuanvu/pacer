import type { AssistantModel } from "./reported";

/**
 * The kind of one `assistant.delta`: answer text, or an activity line such as "Reading tasks…". `reset` comes only from the
 * host: a run ended without an answer (a failed resume), so the text it streamed is dropped before a retried run streams.
 */
export type AssistantDeltaKind = "text" | "activity" | "reset";
/** Where a forwarded delta goes: the turn's ephemeral stream, the frames `subscribeTurn` delivers. */
export type AssistantDeltaSink = (turnId: string, kind: AssistantDeltaKind, text: string) => void;

let sink: AssistantDeltaSink | null = null;

/** The assistant service registers its stream once, so the plugin registry never imports the service. Returns the sink it replaced. */
export function setAssistantDeltaSink(next: AssistantDeltaSink | null): AssistantDeltaSink | null {
  const previous = sink;
  sink = next;
  return previous;
}

/**
 * Forward one `assistant.delta` notification of a plugin serving the assistant point. Ephemeral:
 * the frames reach the turn's stream only, and nothing is written to the event outbox. A turn that
 * is not running drops it, and the stored answer stays the one `finishTurn` recorded.
 */
export function forwardAssistantDelta(turnId: string, kind: AssistantDeltaKind, text: string): void {
  sink?.(turnId, kind, text);
}

/** Something the host learned about a running turn from its agent CLI: a context figure, the model list, or that it has answered. */
export type AssistantTurnFact = { answered: true } | { context: { used: number; max: number } } | { models: AssistantModel[] };
export type AssistantFactSink = (turnId: string, fact: AssistantTurnFact) => void;

let factSink: AssistantFactSink | null = null;

/** The assistant service registers where facts land, as it does for deltas. */
export function setAssistantFactSink(next: AssistantFactSink): void {
  factSink = next;
}

/** Forward one fact of a turn the host is driving; a turn that is not running drops it. Best effort: a fact never fails its turn. */
export function forwardAssistantFact(turnId: string, fact: AssistantTurnFact): void {
  try { factSink?.(turnId, fact); } catch { /* the turn's answer matters more than what it reported on the side */ }
}
