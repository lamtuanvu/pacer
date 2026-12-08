import type { ActionCard } from "@pacer/view-model/wire/assistant";
import { ButtonLink } from "../../ds/Button";

/** A link card. Every other proposal is answered in the composer's place (ProposalPrompt). */
export function ActionCardView({ card }: { card: ActionCard }) {
  return <div className="pc-aurora-card pc-aurora-card--link"><ButtonLink size="sm" href={card.href}>{card.title}</ButtonLink></div>;
}
