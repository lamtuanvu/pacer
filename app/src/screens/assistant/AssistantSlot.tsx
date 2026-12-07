import { Button } from "../../ds/Button";
import { assistantPage, useAssistantHost } from "../../shell/assistant-entry";
import { useTaskContext } from "../task-shared";

/** The `#/assistant` route: only a place. The assistant's lazy host draws the full view here, so it shares the sheet's engine. Until it can, the page has a name and says why. */
export function AssistantSlot() {
  const ops = useTaskContext()?.state.features.ops, host = useAssistantHost(), known = ops?.has("assistant.status");
  return known && host ? <div className="pc-assistant-slot" ref={assistantPage.mount} /> : <section className="pc-assistant-wait">
    <h1>Assistant</h1>
    {ops?.size && !known ? <p role="status">Update pacer to use the assistant.</p>
      : host === null ? <div role="alert">Could not load the assistant. <Button onClick={assistantPage.load}>Try again</Button></div>
      : <p role="status">Loading the assistant…</p>}
  </section>;
}
