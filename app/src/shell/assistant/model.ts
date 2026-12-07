import type { JournalItem, ToolItem } from "../../../../src/assistant/journal";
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

export type StreamFrame = { delta: string } | { status: string } | { done: { state: TurnView["state"]; error?: string } } | { item: JournalItem } | { snapshot: JournalItem[] };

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

/** Plain words for a failed card, never a code. */
export function cardFailure(error: { code?: string; message?: string }): { state: "stale" | "failed"; message: string } {
  if (error.code === "conflict") return { state: "stale", message: "This changed after the assistant suggested it. Refresh the card to use the current state." };
  if (error.code === "not_allowed") return { state: "failed", message: error.message ?? "That is not allowed right now." };
  return { state: "failed", message: error.message ?? "That did not work. Try again from the task page." };
}

export function requestId(): string { return globalThis.crypto?.randomUUID?.() ?? `${Date.now()}-${Math.random()}`; }

/**
 * Folds one stream frame into a turn's journal items. A snapshot replaces them; an item upserts when its `rev` is newer.
 * A delta grows the turn's answer only until the real answer item arrives (rev 1 or more): a late subscriber gets that
 * item in its snapshot and then the replayed deltas, which must not double the text. With no answer item yet, a delta
 * starts a local one (rev 0, so any server item replaces it); its turn id comes from `turnId` or the items held.
 */
export function reduceItems(items: JournalItem[], frame: StreamFrame, turnId?: string): JournalItem[] {
  if ("snapshot" in frame) return frame.snapshot;
  if ("item" in frame) {
    const next = frame.item, at = items.findIndex(i => i.id === next.id);
    if (at < 0) return [...items, next].sort((a, b) => a.seq - b.seq);
    if (next.rev <= items[at]!.rev) return items;
    return items.map((i, n) => (n === at ? next : i));
  }
  if ("delta" in frame) {
    const turn = turnId ?? items[0]?.turnId;
    if (!turn) return items;
    const id = `${turn}:a`, at = items.findIndex(i => i.id === id), held = items[at];
    if (!held) return [...items, { id, turnId: turn, kind: "answer", seq: Math.max(0, ...items.map(i => i.seq)) + 1, rev: 0, text: frame.delta, state: "running" }];
    if (held.kind !== "answer" || held.rev > 0) return items;
    return items.map((i, n) => (n === at ? { ...held, text: held.text + frame.delta } : i));
  }
  return items;
}

export type Row =
  | { kind: "question"; item: Extract<JournalItem, { kind: "question" }> }
  | { kind: "work"; turnId: string; tools: ToolItem[]; live: boolean; ms: number }
  | { kind: "answer"; item: Extract<JournalItem, { kind: "answer" }> }
  | { kind: "receipt"; card: ActionCard }
  | { kind: "notice"; item: Extract<JournalItem, { kind: "notice" }> };

/** The turns' journals as chat rows, in turn order then `seq`. `live` items join their turn; the higher `rev` of one id wins. */
export function rowsFor(turns: TurnView[], live: JournalItem[]): Row[] {
  const order = turns.map(t => t.id);
  for (const i of live) if (!order.includes(i.turnId)) order.push(i.turnId);
  const rows: Row[] = [];
  for (const turnId of order) {
    const byId = new Map<string, JournalItem>();
    const turn = turns.find(t => t.id === turnId);
    for (const i of [...(turn?.items ?? []), ...live.filter(l => l.turnId === turnId)]) {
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
      } else rows.push({ kind: item.kind, item } as Row);
    }
  }
  return rows;
}

/** "Checked 3 things · 4s": the count of tool calls and their summed time. */
export function workSummary(tools: ToolItem[]): string {
  const seconds = tools.reduce((n, t) => n + (t.ms ?? 0), 0) / 1000;
  const time = seconds >= 10 ? `${Math.round(seconds)}s` : `${Number(seconds.toFixed(1))}s`;
  return `Checked ${tools.length} ${tools.length === 1 ? "thing" : "things"} · ${time}`;
}
