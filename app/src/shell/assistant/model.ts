import type { JournalItem, ToolItem } from "../../../../src/assistant/journal";
import type { ContextFigure } from "../../../../src/assistant/reported";
import { compactCount } from "../../../../src/view-model/task-tree";
import type { ActionCard, AssistantScope, TurnView } from "../../../../src/assistant/types";

export interface ScopeChoice { value: string; label: string; scope: AssistantScope }

/** The context chip's choices. "This task" and "This repository" appear only where the app has one in view. */
export function scopeChoices(o: { taskId?: string | null; repo?: string | null; repoLabel?: string | null }): ScopeChoice[] {
  const choices: ScopeChoice[] = [{ value: "dispatch", label: "Dispatch · 7 days", scope: { kind: "dispatch", days: 7 } }];
  if (o.taskId) choices.unshift({ value: "task", label: "This task", scope: { kind: "task", id: o.taskId } });
  if (o.repo) choices.push({ value: "repo", label: o.repoLabel ? `Repository · ${o.repoLabel}` : "This repository", scope: { kind: "repo", repo: o.repo } });
  return choices;
}

/** Opening from a task selects "This task". Otherwise keep the user's last choice if it still applies. */
export function defaultScope(choices: ScopeChoice[], previous?: string): string {
  return choices.find(c => c.value === "task")?.value ?? choices.find(c => c.value === previous)?.value ?? "dispatch";
}

export type StreamFrame = { delta: string } | { status: string } | { done: { state: TurnView["state"]; error?: string } } | { item: JournalItem } | { snapshot: JournalItem[] } | { context: ContextFigure } | { reset: true };

/** Parses `data:` lines of the per-turn SSE stream. Incomplete trailing text is returned for the next chunk. */
export function parseFrames(buffer: string): { frames: StreamFrame[]; rest: string } {
  const frames: StreamFrame[] = [];
  const parts = buffer.split("\n\n");
  const rest = parts.pop() ?? "";
  for (const part of parts) {
    const line = part.split("\n").find(l => l.startsWith("data:"));
    if (!line) continue;
    try {
      const value = JSON.parse(line.slice(5).trim()) as unknown;
      if (value && typeof value === "object") frames.push(value as StreamFrame);
    } catch { /* a malformed frame is ignored; the final turn is read from the service */ }
  }
  return { frames, rest };
}

/** Editable card fields override the proposed params. An empty optional field is left out. */
export function cardParams(card: ActionCard, edits: Record<string, string>): Record<string, unknown> {
  const params: Record<string, unknown> = { ...card.params };
  for (const field of card.editable) {
    const value = (edits[field.name] ?? field.value).trim();
    if (value) params[field.name] = value; else if (field.name === "feedback" || field.name === "reason") delete params[field.name];
  }
  return params;
}

/** What a card proposed, in a few plain words ("Retry Fix updater banner"): its question without the mark, else its title and subject. */
export function cardLabel(card: ActionCard): string {
  return card.question ? card.question.replace(/\?$/, "") : `${card.title}${card.subject ? ` ${card.subject}` : ""}`;
}

/**
 * Plain words for a failed card, never a code. A conflict makes the card stale only when refreshing it can help, that is
 * when its task has moved on (`moved`); any other conflict is the action refused, in the service's words.
 */
export function cardFailure(error: { code?: string; message?: string }, moved = true): { state: "stale" | "failed"; message: string } {
  if (error.code === "conflict" && moved) return { state: "stale", message: "This changed after the assistant suggested it. Refresh the card to use the current state." };
  if (error.code === "not_allowed") return { state: "failed", message: error.message ?? "That is not allowed right now." };
  return { state: "failed", message: error.message ?? "That did not work. Try again from the task page." };
}

export function requestId(): string { return globalThis.crypto?.randomUUID?.() ?? `${Date.now()}-${Math.random()}`; }

/**
 * Folds one stream frame into a turn's journal items. A snapshot replaces them; an item upserts when its `rev` is newer.
 * A delta grows the turn's answer only until the real answer item arrives (rev 1 or more): a late subscriber gets that
 * item in its snapshot and then the replayed deltas, which must not double the text. With no answer item yet, a delta
 * starts a local one (rev 0, last in order, so any server item replaces it); its turn id comes from `turnId` or the items
 * held. `done` settles that local answer, carrying the frame's state and, for a failed turn with no text, its error.
 */
export function reduceItems(items: JournalItem[], frame: StreamFrame, turnId?: string): JournalItem[] {
  if ("snapshot" in frame) return frame.snapshot;
  if ("item" in frame) {
    const next = frame.item, at = items.findIndex(i => i.id === next.id);
    if (at < 0) return [...items, next].sort((a, b) => a.seq - b.seq);
    if (next.rev <= items[at]!.rev) return items;
    return items.map((i, n) => (n === at ? next : i));
  }
  const turn = turnId ?? items[0]?.turnId;
  if (!turn) return items;
  const id = `${turn}:a`, at = items.findIndex(i => i.id === id), held = items[at];
  // Only a local answer (rev 0) is edited here; a server answer item is final and wins.
  if (held && (held.kind !== "answer" || held.rev > 0)) return items;
  // The local answer sorts after every server item, which the server's own answer item then replaces.
  const local = (text: string, state: TurnView["state"]): JournalItem => ({ id, turnId: turn, kind: "answer", seq: Number.MAX_SAFE_INTEGER, rev: 0, text, state });
  const put = (item: JournalItem) => (held ? items.map((i, n) => (n === at ? item : i)) : [...items, item]);
  if ("delta" in frame) return put(local((held?.kind === "answer" ? held.text : "") + frame.delta, "running"));
  // The run that streamed this text failed and another answers: its text goes.
  if ("reset" in frame) return held ? items.filter((_, n) => n !== at) : items;
  if ("done" in frame) {
    // A delta/status/done client never gets an answer item: settle the local one, and give a failed or cancelled turn a row.
    const text = held?.kind === "answer" ? held.text : "", { state, error } = frame.done;
    if (!held && state === "done") return items;
    return put(local(text || (state === "error" || state === "refused" ? error ?? "" : ""), state));
  }
  return items;
}

export type Row =
  | { kind: "question"; item: Extract<JournalItem, { kind: "question" }> }
  | { kind: "work"; turnId: string; tools: ToolItem[]; live: boolean; ms: number }
  | { kind: "answer"; item: Extract<JournalItem, { kind: "answer" }> }
  | { kind: "receipt"; card: ActionCard }
  | { kind: "notice"; item: Extract<JournalItem, { kind: "notice" }> };

/** A turn's journal, or one made from its question and answer when the service sent none (it is older than the app). */
function itemsOf(turn: TurnView): JournalItem[] {
  if (turn.items?.length) return turn.items;
  const base = { turnId: turn.id, rev: 0 };
  return [
    { ...base, id: `${turn.id}:q`, kind: "question", seq: 0, text: turn.question },
    ...(turn.state === "running" ? [] : [{ ...base, id: `${turn.id}:a`, kind: "answer" as const, seq: Number.MAX_SAFE_INTEGER, text: turn.answer ?? "", state: turn.state }]),
  ];
}

/** The turns' journals as chat rows, in turn order then `seq`. `live` items join their turn; the higher `rev` of one id wins. */
export function rowsFor(turns: TurnView[], live: JournalItem[]): Row[] {
  const order = turns.map(t => t.id);
  for (const i of live) if (!order.includes(i.turnId)) order.push(i.turnId);
  const rows: Row[] = [];
  for (const turnId of order) {
    const byId = new Map<string, JournalItem>();
    const turn = turns.find(t => t.id === turnId);
    for (const i of [...(turn ? itemsOf(turn) : []), ...live.filter(l => l.turnId === turnId)]) {
      const held = byId.get(i.id);
      if (!held || i.rev > held.rev) byId.set(i.id, i);
    }
    let work: Extract<Row, { kind: "work" }> | null = null;
    for (const item of [...byId.values()].sort((a, b) => a.seq - b.seq)) {
      if (item.kind === "tool") {
        if (!work) rows.push(work = { kind: "work", turnId, tools: [], live: false, ms: 0 });
        work.tools.push(item);
        work.live ||= item.state === "running";
        work.ms += item.ms ?? 0;
        continue;
      }
      work = null;
      if (item.kind === "proposal") {
        const card = turn?.cards.find(c => c.id === item.cardId);
        if (card && (card.state === "done" || card.state === "failed" || card.state === "dismissed")) rows.push({ kind: "receipt", card });
      } else if (item.kind === "answer") {
        // An empty answer is no row, unless it ended in an error, a refusal or a cancel, which the row can say.
        if (item.text || (item.state !== "done" && item.state !== "running")) rows.push({ kind: "answer", item });
      } else if (item.kind === "question") rows.push({ kind: "question", item });
      else rows.push({ kind: "notice", item });
    }
  }
  return rows;
}

/** "0.6s", "4s": a tool's time, whole seconds from 10. */
export function toolTime(ms: number): string {
  const seconds = ms / 1000;
  return seconds >= 10 ? `${Math.round(seconds)}s` : `${Number(seconds.toFixed(1))}s`;
}

/** "Checked 3 things · 4s": the count of tool calls and their summed time. */
export function workSummary(tools: ToolItem[]): string {
  return `Checked ${tools.length} ${tools.length === 1 ? "thing" : "things"} · ${toolTime(tools.reduce((n, t) => n + (t.ms ?? 0), 0))}`;
}

/** How full a chat's context is, for the meter, its caption and the agent pill. Null when there is no usable figure. */
export function contextView(figure: ContextFigure | null | undefined): { percent: number; caption: string; short: string } | null {
  if (!figure || !(figure.max > 0) || !(figure.used >= 0)) return null;
  const percent = Math.min(100, Math.round(figure.used / figure.max * 100));
  return figure.estimated ? { percent, caption: `about ${percent}% used (estimated)`, short: `context about ${percent}%` }
    : { percent, caption: `${percent}% used · ${compactCount(figure.used)} of ${compactCount(figure.max)} tokens`, short: `context ${percent}%` };
}

/** The words for an answer that ended without text, or with a failure. A state is never a blank bubble. */
export function stateLine(state: TurnView["state"], error: string | null | undefined): string | null {
  if (state === "cancelled") return "Stopped.";
  if (state === "error" || state === "refused") return error || "The assistant could not answer.";
  return null;
}
