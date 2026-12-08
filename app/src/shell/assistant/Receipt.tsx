import type { ActionCard } from "../../../../src/assistant/types";
import { Button } from "../../ds/Button";
import { Icon } from "../../ds/icons";
import { Pill } from "../../ds/Pill";
import { cardLabel } from "./model";
import { clock } from "../../../../src/view-model/time";

const WORDS = { done: ["Done", "good"], failed: ["Failed", "bad"] } as const;

/** What became of a proposal the user settled, drawn from the card by the host: its title, the outcome in words, and the result. */
export function Receipt({ card, onTryAgain }: { card: ActionCard; onTryAgain?: (card: ActionCard) => void }) {
  const subject = card.subject ? ` ${card.subject}` : "";
  const time = card.decidedAt ? <time className="pc-assistant-receipt__time" dateTime={new Date(card.decidedAt * 1000).toISOString()}>{clock(card.decidedAt, Date.now() / 1000)}</time> : null;
  if (card.state === "dismissed") return <div className="pc-assistant-receipt"><Icon name="close" /><span className="pc-assistant-receipt__text"><span className="pc-assistant-receipt__title">You dismissed:</span> {cardLabel(card)}</span>{time}</div>;
  const [word, tone] = WORDS[card.state as keyof typeof WORDS] ?? WORDS.done;
  return <div className="pc-assistant-receipt"><span className="pc-assistant-receipt__title">{card.title}</span>{subject && <span>{subject}</span>}<Pill tone={tone}>{word}</Pill>{card.result && <span className="pc-assistant-receipt__result">{card.result}</span>}{time}{card.state === "failed" && onTryAgain && <Button size="sm" variant="quiet" onClick={() => onTryAgain(card)}>Try again</Button>}</div>;
}
