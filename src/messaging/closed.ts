import { awaitsAnswer, type TaskRecord } from "../tasks/types";
import type { Message } from "./types";

/** A closed task takes no more messages. */
export const isClosed = (t: TaskRecord) => !!t.review || !!t.dismissed || !!t.msgClosed || t.state === "stopped";

/** Written by pacer rather than by an agent or a person: a nudge, or a report of a run's end or of undelivered messages. */
const pacerWrote = (m: Message) => m.from === "broker" || m.kind === "report" && /^(report|undelivered|held):/.test(m.requestId ?? "");

/**
 * The task waits for an answer to its question, and the message goes out with that answer: pacer wrote it, or it was sent
 * before the run ended with the question. What someone sends the task after that is a reply, which needs no answer first.
 */
export function waitsForAnswer(t: TaskRecord, m: Message): boolean {
  return awaitsAnswer(t) && (pacerWrote(m) || m.createdAt < Math.max(t.settledAt ?? 0, t.attempts.at(-1)?.endedAt ?? 0));
}
