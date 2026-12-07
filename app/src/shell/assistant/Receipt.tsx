import type { ActionCard } from "../../../../src/assistant/types";
import { Icon } from "../../ds/icons";
import { Pill } from "../../ds/Pill";

const WORDS = { done: ["Done", "good"], failed: ["Failed", "bad"] } as const;

/** What became of a proposal the user settled, drawn from the card by the host: its title, the outcome in words, and the result. */
export function Receipt({ card }: { card: ActionCard }) {
  if (card.state === "dismissed") return <div className="pc-assistant-receipt"><Icon name="close" /><span><span className="pc-assistant-receipt__title">You dismissed</span> {card.title}</span></div>;
  const [word, tone] = WORDS[card.state as keyof typeof WORDS] ?? WORDS.done;
  return <div className="pc-assistant-receipt"><span className="pc-assistant-receipt__title">{card.title}</span><Pill tone={tone}>{word}</Pill>{card.result && <span className="pc-assistant-receipt__result">{card.result}</span>}</div>;
}
