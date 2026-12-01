/** Board 1: the conversation rail. Decisions with reasons, questions and stored messages, oldest first. The planner takes none. */
import { useId } from "preact/hooks";
import { Pill } from "../../ds/Pill";
import { clock } from "../../../../src/view-model/time";
import { questionStatusLabel, RUN_MESSAGES_ERROR } from "../../../../src/view-model/runs";
import { notDeliveredWords, PLANNER_HOLD } from "../../../../src/view-model/words";
import type { RailEntry } from "../../../../src/view-model/run-board";

const QUESTION_TONE: Record<string, "warn" | "good" | "neutral"> = { open: "warn", answered: "good" };

function when(at: number, now: number): string {
  return at > 0 ? clock(at, now) : "";
}

export function ConversationRail({ entries, now, messagesError }: {
  entries: RailEntry[];
  now: number;
  /** The message log could not be read, so entries may miss messages. */
  messagesError?: boolean;
}) {
  const id = useId();
  return (
    <section className="rv-section" aria-labelledby={`${id}-h`}>
      <h2 className="rv-title" id={`${id}-h`}>Conversation</h2>
      {messagesError ? <p className="rv-cap" role="status">{RUN_MESSAGES_ERROR}</p> : null}
      {entries.length === 0
        ? <p className="rv-cap">Nothing yet. Decisions and questions appear here.</p>
        : (
          <ol className="rv-rail" aria-label="Decisions, questions and messages">
            {entries.map(entry => (
              <li key={`${entry.kind}:${entry.id}`} className={`rv-rail-item${entry.kind === "question" && entry.status === "open" ? " rv-rail-item--you" : ""}`}>
                {entry.kind === "decision" && <>
                  <span className="rv-rail-kind">{entry.actor} decided{entry.stepId ? ` · ${entry.stepId}` : ""}{when(entry.at, now) ? ` · ${when(entry.at, now)}` : ""}</span>
                  <p className="rv-text"><strong>{entry.title}</strong></p>
                  {entry.reason ? <p className="rv-text">{entry.reason}</p> : null}
                </>}
                {entry.kind === "question" && <>
                  <span className="rv-rail-kind">Question{entry.stepId ? ` · ${entry.stepId}` : ""}{when(entry.at, now) ? ` · ${when(entry.at, now)}` : ""}</span>
                  <p className="rv-text">{entry.text}</p>
                  <span className="rv-row">
                    <Pill tone={QUESTION_TONE[entry.status] ?? "neutral"}>{questionStatusLabel(entry.status)}</Pill>
                    {entry.answer ? <span className="rv-text">Answer: {entry.answer}</span> : null}
                  </span>
                  {entry.note ? <p className="rv-cap">Note: {entry.note}</p> : null}
                </>}
                {entry.kind === "message" && <>
                  <span className="rv-rail-kind">{entry.mine ? "To the planner" : "From the planner"}{when(entry.at, now) ? ` · ${when(entry.at, now)}` : ""}</span>
                  <p className="rv-text">{entry.body}</p>
                  {entry.undelivered ? <>
                    <Pill tone="warn">{notDeliveredWords}</Pill>
                    <p className="rv-text">{PLANNER_HOLD}</p>
                  </> : null}
                </>}
              </li>
            ))}
          </ol>
        )}
    </section>
  );
}
