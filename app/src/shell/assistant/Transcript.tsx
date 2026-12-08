import type { ActionCard, TurnView } from "@pacer/view-model/wire/assistant";
import { AuroraAvatar, Thinking } from "../../ds/AuroraSheet";
import { ButtonLink } from "../../ds/Button";
import { Prose } from "../../ds/Prose";
import { ActionCardView } from "./ActionCardView";
import { Receipt } from "./Receipt";
import { WorkRun } from "./WorkRun";
import { memo } from "preact/compat";
import { stateLine, type Row } from "./model";
import { useReveal } from "./reveal";

/** The sheet's conversation as chat rows: each question, then one reply holding the turn's tool work, answer and proposals. */
export function Transcript({ rows, turns, liveTurnId, status, still = false, onTryAgain }: { rows: Row[]; turns: TurnView[]; liveTurnId: string | null; status: string; /** The Still aurora preference: the running turn shows no motion. */ still?: boolean; onTryAgain: (card: ActionCard) => void }) {
  return <>{groups(rows).map(({ turnId, rows: mine }) => {
    const live = turnId === liveTurnId;
    return <TurnGroup key={turnId} rows={mine} turn={turns.find(t => t.id === turnId)} live={live} status={live ? status : ""} still={still} onTryAgain={onTryAgain} />;
  })}</>;
}

/** The row's data, not its wrapper: rows are rebuilt on every render, their items and cards are not. */
const same = (a: Row, b: Row): boolean =>
  a.kind === "work" ? b.kind === "work" && a.live === b.live && a.turnId === b.turnId && a.tools.length === b.tools.length && a.tools.every((t, i) => t === b.tools[i])
  : a.kind === "receipt" ? b.kind === "receipt" && a.card === b.card
  : a.kind === b.kind && "item" in b && a.item === b.item;

interface GroupProps { rows: Row[]; turn: TurnView | undefined; live: boolean; status: string; still: boolean; onTryAgain: (card: ActionCard) => void }

const SETTLED = ["done", "failed", "dismissed"];

/** One turn. It re-renders only when its own rows, turn or live status change, not on every delta of another turn. */
const TurnGroup = memo(function TurnGroup({ rows: mine, turn, live, status, still, onTryAgain }: GroupProps) {
  const question = mine.find(row => row.kind === "question");
  const reply = mine.filter(row => row.kind !== "question");
  const answered = reply.some(row => row.kind === "answer" && !!row.item.text);
  const working = reply.some(row => row.kind === "work" && row.live);
  // Pending proposals are answered in the composer's place, so only link cards stay here. A settled proposal of a turn
  // saved before journals has no proposal item to draw its receipt from; it gets one here.
  const receipted = new Set(reply.flatMap(row => row.kind === "receipt" ? [row.card.id] : []));
  const cards = (turn?.cards ?? []).filter((card: ActionCard) => !receipted.has(card.id));
  const links = cards.filter(card => card.op === "navigate");
  const older = cards.filter(card => card.op !== "navigate" && SETTLED.includes(card.state) && !turn?.items?.some(i => i.kind === "proposal" && i.cardId === card.id));
  // A stopped or failed turn whose journal holds no answer item still says so in words.
  const missing = !live && turn && !reply.some(row => row.kind === "answer") ? stateLine(turn.state, turn.error) : null;
  // The log announces nothing from a turn: the sheet's announcer says the finished answer once. Only streaming text is hidden from reading.
  return <div className="pc-assistant-turn" aria-live="off" data-still={still ? "true" : undefined}>
    {question?.kind === "question" && <div className="pc-aurora-msg">{question.item.text}</div>}
    {(reply.length > 0 || live || links.length > 0 || older.length > 0 || missing) && <div className="pc-aurora-reply"><AuroraAvatar /><div className="pc-aurora-reply__body">
      {reply.map(row => {
        if (row.kind === "work") return <WorkRun key={`${row.turnId}:work:${row.tools[0]!.id}`} tools={row.tools} running={row.live} turnLive={live} />;
        if (row.kind === "answer") return <Answer key={row.item.id} item={row.item} error={turn?.error} live={live} still={still} />;
        if (row.kind === "receipt") return <Receipt key={row.card.id} card={row.card} onTryAgain={onTryAgain} />;
        if (row.kind === "notice") return <p key={row.item.id} className="pc-assistant-state">{row.item.text}</p>;
        return null;
      })}
      {live && !answered && !working && <Thinking label={status} />}
      {missing && <p className="pc-assistant-state">{missing}</p>}
      {turn && turn.citations.length > 0 && <div className="pc-aurora-reply__actions">{turn.citations.map(c => <ButtonLink key={c.href} size="sm" href={c.href}>{c.label}</ButtonLink>)}</div>}
      {older.map(card => <Receipt key={card.id} card={card} onTryAgain={onTryAgain} />)}
      {links.map(card => <ActionCardView key={card.id} card={card} />)}
    </div></div>}
  </div>;
}, (a, b) => a.turn === b.turn && a.live === b.live && a.status === b.status && a.still === b.still && a.onTryAgain === b.onTryAgain && a.rows.length === b.rows.length && a.rows.every((row, i) => same(row, b.rows[i]!)));

/** A turn's answer. While it is written, a caret at its end shows that it is still being written (AssistantSheet2 board). */
function Answer({ item, error, live, still }: { item: Extract<Row, { kind: "answer" }>["item"]; error: string | null | undefined; live: boolean; still: boolean }) {
  const text = useReveal(item.id, item.text, live, still);
  const line = stateLine(item.state, error ?? item.text);
  const writing = live && item.state === "running" || text.length < item.text.length;
  return <div className="pc-assistant-answer" data-streaming={writing ? "true" : undefined}>
    {text && <div aria-hidden={writing ? "true" : undefined}><Prose text={text} /></div>}
    {line && line !== item.text && <p className="pc-assistant-state">{line}</p>}
  </div>;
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
