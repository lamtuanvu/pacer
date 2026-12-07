import type { ActionCard, TurnView } from "../../../../src/assistant/types";
import { AuroraAvatar, Thinking } from "../../ds/AuroraSheet";
import { ButtonLink } from "../../ds/Button";
import { Prose } from "../../ds/Prose";
import { ActionCardView } from "./ActionCardView";
import { Receipt } from "./Receipt";
import { WorkRun } from "./WorkRun";
import type { Row } from "./model";

type Call = <T>(op: string, params: unknown) => Promise<T>;

/** The words for an answer that ended without text, or with a failure. A state is never a blank bubble. */
function stateLine(state: TurnView["state"], error: string | null | undefined): string | null {
  if (state === "cancelled") return "Stopped.";
  if (state === "error" || state === "refused") return error || "The assistant could not answer.";
  return null;
}

/** The sheet's conversation as chat rows: each question, then one reply holding the turn's tool work, answer and proposals. */
export function Transcript({ rows, turns, liveTurnId, status, call, onNewTask, reload }: {
  rows: Row[]; turns: TurnView[]; liveTurnId: string | null; status: string;
  call: Call; onNewTask: (goal: string, turn: TurnView) => void; reload: (turn: TurnView) => Promise<void>;
}) {
  return <>{groups(rows).map(({ turnId, rows: mine }) => {
    const turn = turns.find(t => t.id === turnId);
    const live = turnId === liveTurnId;
    const question = mine.find(row => row.kind === "question");
    const reply = mine.filter(row => row.kind !== "question");
    const answered = reply.some(row => row.kind === "answer" && !!row.item.text);
    const working = reply.some(row => row.kind === "work" && row.live);
    // Proposals not shown as receipts stay as cards until the proposal prompt takes them over.
    const receipted = new Set(reply.flatMap(row => row.kind === "receipt" ? [row.card.id] : []));
    const cards = (turn?.cards ?? []).filter((card: ActionCard) => !receipted.has(card.id));
    // A stopped or failed turn whose journal holds no answer item still says so in words.
    const missing = !live && turn && !reply.some(row => row.kind === "answer") ? stateLine(turn.state, turn.error) : null;
    return <div key={turnId} className="pc-assistant-turn">
      {question?.kind === "question" && <div className="pc-aurora-msg">{question.item.text}</div>}
      {(reply.length > 0 || live || cards.length > 0) && <div className="pc-aurora-reply" aria-hidden={live ? "true" : undefined}><AuroraAvatar /><div className="pc-aurora-reply__body">
        {reply.map(row => {
          if (row.kind === "work") return <WorkRun key={`${row.turnId}:work:${row.tools[0]!.id}`} tools={row.tools} running={row.live} turnLive={live} />;
          if (row.kind === "answer") {
            const line = stateLine(row.item.state, turn?.error ?? row.item.text);
            return <div key={row.item.id} className="pc-assistant-answer">
              {row.item.text && <Prose text={row.item.text} />}
              {line && line !== row.item.text && <p className="pc-assistant-state">{line}</p>}
            </div>;
          }
          if (row.kind === "receipt") return <Receipt key={row.card.id} card={row.card} />;
          if (row.kind === "notice") return <p key={row.item.id} className="pc-assistant-state">{row.item.text}</p>;
          return null;
        })}
        {live && !answered && !working && <Thinking label={status} />}
        {missing && <p className="pc-assistant-state">{missing}</p>}
        {turn && turn.citations.length > 0 && <div className="pc-aurora-reply__actions">{turn.citations.map(c => <ButtonLink key={c.href} size="sm" href={c.href}>{c.label}</ButtonLink>)}</div>}
        {turn && cards.map(card => <ActionCardView key={card.id} card={card} call={call} onNewTask={goal => onNewTask(goal, turn)}
          record={async (state, result) => { await call("assistant.card.record", { turnId: turn.id, cardId: card.id, state, ...(result ? { result } : {}) }); }}
          onRefresh={async () => { await call("assistant.card.refresh", { turnId: turn.id, cardId: card.id }); await reload(turn); }} />)}
      </div></div>}
    </div>;
  })}</>;
}

/** Rows come in turn order. A question or a row of another turn starts a group; a receipt joins the turn before it. */
function groups(rows: Row[]): { turnId: string; rows: Row[] }[] {
  const out: { turnId: string; rows: Row[] }[] = [];
  for (const row of rows) {
    const turnId = row.kind === "receipt" ? out[out.length - 1]?.turnId : row.kind === "work" ? row.turnId : row.item.turnId;
    const last = out[out.length - 1];
    if (last && turnId === last.turnId) last.rows.push(row);
    else if (turnId) out.push({ turnId, rows: [row] });
  }
  return out;
}
