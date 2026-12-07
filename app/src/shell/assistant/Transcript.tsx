import type { ActionCard, TurnView } from "../../../../src/assistant/types";
import { AuroraAvatar, Thinking } from "../../ds/AuroraSheet";
import { ButtonLink } from "../../ds/Button";
import { Prose } from "../../ds/Prose";
import { ActionCardView } from "./ActionCardView";
import { Receipt } from "./Receipt";
import { WorkRun } from "./WorkRun";
import { memo } from "preact/compat";
import { stateLine, type Row } from "./model";

type Call = <T>(op: string, params: unknown) => Promise<T>;

/** The sheet's conversation as chat rows: each question, then one reply holding the turn's tool work, answer and proposals. */
export function Transcript({ rows, turns, liveTurnId, status, call, onNewTask, reload }: {
  rows: Row[]; turns: TurnView[]; liveTurnId: string | null; status: string;
  call: Call; onNewTask: (goal: string, turn: TurnView) => void; reload: (turn: TurnView) => Promise<void>;
}) {
  return <>{groups(rows).map(({ turnId, rows: mine }) => {
    const live = turnId === liveTurnId;
    return <TurnGroup key={turnId} rows={mine} turn={turns.find(t => t.id === turnId)} live={live} status={live ? status : ""} call={call} onNewTask={onNewTask} reload={reload} />;
  })}</>;
}

/** The row's data, not its wrapper: rows are rebuilt on every render, their items and cards are not. */
const same = (a: Row, b: Row): boolean =>
  a.kind === "work" ? b.kind === "work" && a.live === b.live && a.turnId === b.turnId && a.tools.length === b.tools.length && a.tools.every((t, i) => t === b.tools[i])
  : a.kind === "receipt" ? b.kind === "receipt" && a.card === b.card
  : a.kind === b.kind && "item" in b && a.item === b.item;

interface GroupProps { rows: Row[]; turn: TurnView | undefined; live: boolean; status: string; call: Call; onNewTask: (goal: string, turn: TurnView) => void; reload: (turn: TurnView) => Promise<void> }

/** One turn. It re-renders only when its own rows, turn, live status or handlers change, not on every delta of another turn. The host keeps the handlers stable while the api is. */
const TurnGroup = memo(function TurnGroup({ rows: mine, turn, live, status, call, onNewTask, reload }: GroupProps) {
  const question = mine.find(row => row.kind === "question");
  const reply = mine.filter(row => row.kind !== "question");
  const answered = reply.some(row => row.kind === "answer" && !!row.item.text);
  const working = reply.some(row => row.kind === "work" && row.live);
  // Proposals not shown as receipts stay as cards until the proposal prompt takes them over.
  const receipted = new Set(reply.flatMap(row => row.kind === "receipt" ? [row.card.id] : []));
  const cards = (turn?.cards ?? []).filter((card: ActionCard) => !receipted.has(card.id));
  // A stopped or failed turn whose journal holds no answer item still says so in words.
  const missing = !live && turn && !reply.some(row => row.kind === "answer") ? stateLine(turn.state, turn.error) : null;
  // The log announces nothing from a turn: the sheet's announcer says the finished answer once. Only streaming text is hidden from reading.
  return <div className="pc-assistant-turn" aria-live="off">
    {question?.kind === "question" && <div className="pc-aurora-msg">{question.item.text}</div>}
    {(reply.length > 0 || live || cards.length > 0) && <div className="pc-aurora-reply"><AuroraAvatar /><div className="pc-aurora-reply__body">
      {reply.map(row => {
        if (row.kind === "work") return <WorkRun key={`${row.turnId}:work:${row.tools[0]!.id}`} tools={row.tools} running={row.live} turnLive={live} />;
        if (row.kind === "answer") {
          const line = stateLine(row.item.state, turn?.error ?? row.item.text);
          const streaming = live && row.item.state === "running";
          return <div key={row.item.id} className="pc-assistant-answer">
            {row.item.text && <div aria-hidden={streaming ? "true" : undefined}><Prose text={row.item.text} /></div>}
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
}, (a, b) => a.turn === b.turn && a.live === b.live && a.status === b.status && a.call === b.call && a.onNewTask === b.onNewTask && a.reload === b.reload && a.rows.length === b.rows.length && a.rows.every((row, i) => same(row, b.rows[i]!)));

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
