import type { QueuedFollowUp } from "./queue";
import { Button } from "../../ds/Button";

/** Why the queue is waiting, in words. Only the first card says it; the others wait behind it. */
export type QueueHold = { kind: "turn" } | { kind: "summary" } | { kind: "proposal" } | { kind: "stopped" } | { kind: "unfinished" } | { kind: "failed"; itemId: string | null; error: string } | { kind: "offline" } | { kind: "unavailable" } | { kind: "moved" } | { kind: "idle" };

const WAITING: Record<QueueHold["kind"], string> = {
  turn: "Queued · sends when this answer finishes",
  summary: "Queued · sends when the summary is done",
  proposal: "Queued · sends after you answer the proposal",
  stopped: "Queued · paused because you stopped the answer",
  unfinished: "Queued · paused because the last answer did not finish",
  failed: "Queued · paused",
  offline: "Queued · sends when pacer reconnects",
  unavailable: "Queued · waits until the assistant is available",
  moved: "Queued · this chat runs on another agent",
  idle: "Queued · press Send now",
};

/**
 * The follow-ups waiting for the assistant, in the composer's place or above it. What the user typed is their own
 * text; every other word is the host's. "Send now" stops the running answer, if any, and asks this one next.
 */
export function QueueCards({ items, hold, sending, sendBlocked, onSendNow, onRemove }: { items: QueuedFollowUp[]; hold: QueueHold; sending: string | null; sendBlocked?: string; onSendNow: (item: QueuedFollowUp) => void; onRemove: (item: QueuedFollowUp) => void }) {
  if (!items.length) return null;
  return <section className="pc-assistant-queue" aria-label="Queued follow-ups">
    <ul>{items.map((item, at) => <li key={item.id} className="pc-assistant-queue__card">
      <div className="pc-assistant-queue__text">
        <span className="pc-assistant-queue__eyebrow">{item.id === sending ? "Sending…" : item.sending ? "Queued · may already have been sent" : at === 0 ? WAITING[hold.kind] : "Queued · after the one above"}</span>
        <span id={`queued-${item.id}`} className="pc-assistant-queue__body">{item.text}</span>
        {!!item.mentions?.length && <span className="pc-assistant-queue__note">With {item.mentions.map(m => m.label).join(", ")}</span>}
        {hold.kind === "failed" && hold.itemId === item.id && <span className="pc-assistant-queue__error" role="status">Could not send: {hold.error}</span>}
      </div>
      <Button size="sm" aria-describedby={`queued-${item.id}`} disabled={!!sendBlocked} title={sendBlocked} onClick={() => onSendNow(item)}>Send now</Button>
      <Button size="sm" variant="ghost" aria-describedby={`queued-${item.id}`} onClick={() => onRemove(item)}>Remove</Button>
    </li>)}</ul>
  </section>;
}
