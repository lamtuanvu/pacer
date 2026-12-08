import { Button } from "../../ds/Button";
import { UsageMeter } from "../../ds/UsageMeter";
import type { Assistant } from "./engine";
import { contextView } from "./model";

/** Where pacer summarises older turns by itself before the next question (`SUMMARISE_AT` on the service). */
const SUMMARISE_AT = 90;

/** The full view's Context section: how full the chat is. Nothing until there is a figure. */
export function ContextMeter({ assistant }: { assistant: Assistant }) {
  const view = contextView(assistant.contextFigure);
  if (!view) return null;
  return <section aria-label="Context">
    <h2>Context</h2>
    <UsageMeter used={view.percent} pace={SUMMARISE_AT} tone="neutral" size="slim" text="none" label="Context window used" valueText={view.caption} />
    <p>{view.caption}</p>
    <p>The tick marks {SUMMARISE_AT}%, where pacer summarises older turns.</p>
    {!assistant.summariseBlocked && <div><Button size="sm" variant="ghost" onClick={() => void assistant.summarise()}>Summarise now</Button></div>}
  </section>;
}
