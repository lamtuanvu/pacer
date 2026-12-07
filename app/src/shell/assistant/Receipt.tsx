import type { ActionCard } from "../../../../src/assistant/types";
import { Pill } from "../../ds/Pill";

const WORDS = { done: ["Done", "good"], failed: ["Failed", "bad"], dismissed: ["Dismissed", "neutral"] } as const;

/** What became of a proposal the user settled: its host-drawn title, the outcome in words, and the result. */
export function Receipt({ card }: { card: ActionCard }) {
  const [word, tone] = WORDS[card.state as keyof typeof WORDS] ?? WORDS.dismissed;
  return <div className="pc-assistant-receipt"><span className="pc-assistant-receipt__title">{card.title}</span><Pill tone={tone}>{word}</Pill>{card.result && <span className="pc-assistant-receipt__result">{card.result}</span>}</div>;
}
