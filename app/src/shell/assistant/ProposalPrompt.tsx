import { useState } from "preact/hooks";
import type { ActionCard } from "../../../../src/assistant/types";
import { Button } from "../../ds/Button";
import { Field, TextArea, TextInput } from "../../ds/Controls";
import { Pill } from "../../ds/Pill";
import { cardFailure, cardParams, requestId } from "./model";

/** Said when the action ran but the service could not store that, so the card would look unanswered after a reload. */
const UNSAVED = "Done, but pacer could not save this to the chat. Do not run it again.";
const VERBS: Record<string, string> = { retry: "Retry", stop: "Stop task", answer: "Send answer", submit: "Open New task", "delegation.pause": "Pause delegation", "delegation.resume": "Resume delegation" };

/**
 * One proposal, drawn in the composer's place. The title and summary come from the host; the assistant's own words sit
 * apart, labelled. Nothing runs until the user presses the one primary button, and the state the card lands in is handed
 * to `settle`, which the host turns into a receipt in the transcript.
 */
export function ProposalPrompt({ card, position, total, edits, onEdit, call, record, onRefresh, onNewTask, settle, onReply }: {
  card: ActionCard; position: number; total: number;
  /** The user's edits to this card's fields. The host keeps them, so they survive "Reply instead". */
  edits: Record<string, string>; onEdit: (name: string, value: string) => void;
  call: <T>(op: string, params: unknown) => Promise<T>;
  record: (state: "done" | "failed" | "dismissed" | "stale", result?: string) => Promise<void>;
  onRefresh: () => Promise<void>;
  onNewTask: (goal: string, repo: string) => void;
  settle: (state: "done" | "failed" | "dismissed" | "stale", result?: string) => void;
  onReply: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const stale = card.state === "stale";
  // A stale or failed card shows why it is back; a failed one is here because the user chose to try again.
  const note = message ?? (stale || card.state === "failed" ? card.result ?? null : null);
  const run = async () => {
    if (busy) return;
    setBusy(true);
    try {
      const params = cardParams(card, edits);
      if (card.op === "dispatch.submit") {
        onNewTask(String(params.goal ?? ""), String(params.repo ?? ""));
        const saved = await record("done", "Opened the New task composer.").then(() => true, () => false);
        settle("done", saved ? "Opened the New task composer." : UNSAVED);
        return;
      }
      await call(card.op, card.op === "delegation.resume" ? {} : card.op === "delegation.pause" ? params : { ...params, requestId: requestId() });
      // The action ran. If recording it fails that is said, not treated as the action failing.
      const saved = await record("done", "Done.").then(() => true, () => false);
      settle("done", saved ? "Done." : UNSAVED);
    } catch (error) {
      const failure = cardFailure(error as { code?: string; message?: string });
      settle(failure.state, failure.message);
      await record(failure.state, failure.message).catch(() => undefined);
    } finally { setBusy(false); }
  };
  const dismiss = async () => {
    setBusy(true);
    try { await record("dismissed"); settle("dismissed"); }
    catch { setMessage("Could not dismiss this card. Try again."); }
    finally { setBusy(false); }
  };
  const refresh = () => { setBusy(true); setMessage(null); void onRefresh().catch(() => setMessage("Could not refresh this card.")).finally(() => setBusy(false)); };
  const label = VERBS[card.op.replace(/^(dispatch|task)\./, "")] ?? card.title;
  const heading = `proposal-${card.id}`;
  return <section className="pc-assistant-prompt" data-assistant-prompt data-autofocus tabIndex={-1} aria-labelledby={heading} data-state={card.state}>
    <div className="pc-assistant-prompt__head">
      <div className="pc-assistant-prompt__title"><span className="pc-assistant-prompt__eyebrow">pacer needs your answer</span><h2 id={heading}>{card.question ?? card.title}</h2></div>
      <Pill tone="neutral">{position} of {total}</Pill>
    </div>
    {/* The rows say what the summary would; showing both would state each fact twice. */}
    {card.facts?.length
      ? <dl className="pc-assistant-prompt__facts">{card.facts.map(fact => <div key={fact.label}><dt>{fact.label}</dt><dd>{fact.value}</dd></div>)}</dl>
      : <p className="pc-assistant-prompt__summary">{card.summary}</p>}
    {card.editable.map(field => <Field key={field.name} label={field.label}>
      {field.name === "text" || field.name === "goal"
        ? <TextArea value={edits[field.name] ?? field.value} onInput={event => onEdit(field.name, event.currentTarget.value)} rows={3} />
        : <TextInput value={edits[field.name] ?? field.value} onInput={event => onEdit(field.name, event.currentTarget.value)} />}
    </Field>)}
    {card.why && <blockquote className="pc-aurora-card__why"><span className="pc-aurora-card__why-label">The assistant's note</span>{card.why}</blockquote>}
    {note && <p className="pc-aurora-card__result" role="status">{note}</p>}
    <div className="pc-assistant-prompt__actions">
      {stale
        ? <Button size="sm" variant="primary" busy={busy} onClick={refresh}>Refresh card</Button>
        : <Button size="sm" variant="primary" busy={busy} onClick={() => void run()}>{label}</Button>}
      <Button size="sm" disabled={busy} onClick={() => void dismiss()}>Dismiss</Button>
      <span className="pc-assistant-prompt__spacer" />
      <Button size="sm" variant="ghost" disabled={busy} onClick={onReply}>Reply instead</Button>
    </div>
    <p className="pc-assistant-prompt__note">Nothing runs until you choose. Your answer stays in the chat as a one-line record.</p>
  </section>;
}
